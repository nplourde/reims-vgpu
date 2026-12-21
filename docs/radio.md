# The radio work: what the branches have done so far

A running record of the Wi-Fi, Bluetooth and AWDL work on the local branches,
and where it stands against the goal:

> **Wi-Fi and Bluetooth working on the x86-64 macOS guest, with AirDrop,
> Continuity and Screen Mirroring working.**

Recorded 2026-12-19. [qemu.md](qemu.md) holds what the fork does today (its
"x86-64 macOS guests: Bluetooth" and ": Wi-Fi" sections, and the fork table's
`usb-bt-hci` and `reims-wlan-pci` rows); this file holds what each branch did
to get there, what is measured and what is not, and what is still open — the
objectives, milestones and verification tracker for past, current and future
work is [project-log.md](project-log.md), and how the pieces fit together —
Bluetooth, Wi-Fi, AWDL and AirDrop, guest to air — is
[radio-architecture.md](radio-architecture.md). Where a claim is checked against a
run it is tagged *measured*; the rest is read from code or from the
experiment records named below.

## The shape of the answer

- **Guest Wi-Fi** is a paravirtual card: QEMU's `reims-wlan-pci` (1234:574c),
  whose radio side is `reims-wifi-radio`, a host helper that owns a monitor
  vif on the host's MT7921K and relays 802.11 frames over a SEQPACKET socket.
  Inside the card a synthetic AP (open BSS `reims`) terminates infrastructure
  traffic; AWDL frames go to the real air untouched. The guest's driver is
  `AirportMtkWlan`'s paravirtual HAL (`hal_pv`, `MtkPvRadio`), carried as
  `guest/prebuilt-wlan`.
- **Guest Bluetooth** is the host's USB adapter through QEMU's `usb-bt-hci`
  (`reims-ctl set VM --bluetooth host`), presented as a MediaTek MT7921
  module; the guest needs `MtkBtGraft` (`guest/prebuilt-bluetooth`, a Graft
  plugin patching bluetoothd for MediaTek controllers) and its
  `AirportMtkBtFw`.
- **AirDrop, Continuity and Mirroring ride on that**: AWDL (the peer-to-peer
  Wi-Fi the Apple features synchronize on) is the hard part — channel
  hopping in step with real peers, frames the air answers, action-frame
  exchange. AWDL is the open front; the infrastructure path underneath it is
  done.

## The branches, in the order they were built

One line, not a forest: every radio branch descends from `bluetooth-host`,
which descends from `d06718de7` (the fork's master at the time). The local
`master` (`ca7d20a94`) is 93 commits behind `origin/master` and carries no
radio work; it is the base everything below was measured against. The
chain's own branch was renamed on Dec 19: `wifi-radio-spike` became
`guest-radio`, the objective's own words, the `steelbrain/` prefix dropped
so the superproject's branch carries the QEMU branch's name; the
narrative below keeps the name each branch carried when its work was
recorded, and `bluetooth-host` is checked into the chain (it is an
ancestor of the current tip — merging it is a no-op).

```
d06718de7 ─ bluetooth-host (0252a661e, Dec 12) ─ Wi-Fi chain (51 commits, Dec 13–15)
                                    │                    ├─ steelbrain/awdl-action-pad (e0687794e)  waypoint
                                    │                    ├─ steelbrain/awdl27 (de5c39e74)           waypoint
                                    │                    └─ steelbrain/c6-scan = wifi-radio-spike (5cd7b8d12)  committed tip
                                    └─ steelbrain/awdl-identity (c891aa5ca, Dec 18)  5 commits past the tip
```

### bluetooth-host — the host's Bluetooth adapter (Dec 12, 10 commits, pushed to `fork/bluetooth-host`)

- `7a5c0606e` takes vendor/qemu from nplourde's fork, with `usb-bt-hci` (pin
  `9322a756`); `8e36ddf99` gives a VM the host's Bluetooth controller:
  `reims-ctl set VM --bluetooth host`.
- The adapter's path went through one design change: a root broker as a
  systemd service (`a9d72f3cb`) was replaced by handing QEMU the adapter over
  usbfs directly, with no root broker (`2138d9372`); `77ad13a4e` has
  `install-ctl` check and change the host's groups, udev rule and `min_ttl`
  from containers, and `822f73394` names the broker's command through the
  distrobox reims-ctl runs in.
- `d846d2c93` puts what macOS needs for the host's adapter in the OpenCore
  image (`MtkBtGraft` from `guest/prebuilt-bluetooth`, the old image kept as
  `opencore.before-bluetooth.qcow2`); without the plugin bluetoothd took an
  internal Broadcom controller's path (BCM_4350C2) and stayed dead.
  `63d5024fa` and `eb3f27100` record the outcome.
- **State: working.** *Measured* on macOS 26.7.1 (25G241) with an MT7921K
  (0e8d:0608, firmware 20260224): bluetoothd takes the adapter as an external
  dongle (SRS_7922), and Bluetooth headphones paired and played through the
  VM. The guest's `AirportMtkBtFw` matches the device and is not needed for
  firmware the device never loads.

### The Wi-Fi chain — `wifi-radio-spike` and `steelbrain/c6-scan` (same tip, `5cd7b8d12`, Dec 13–15, 51 commits)

Built phase by phase on the original plan (Track B,
`~/.claude/plans/make-a-plan-for-polymorphic-puppy.md`):

- **Phase 0, spikes** (`5dce20ce4`, `spikes/wifi/`): monitor mode, a radiotap
  injector (`wlinject`) and the three ACK methods. The finding that shaped
  everything after it: *measured*, a plain monitor-injected frame to an
  unknown peer gets no hardware ACK — only an associated / STA-known MAC is
  answered — so the design keeps the guest's MACs registered in the firmware.
  Two installer fixes rode along.
- **Phase 1, the helper** (`2a04511af`): `crates/reims-wifi-radio`, its own
  workspace, one instance per running VM: it owns a monitor vif named for the
  VM, never touches the host's interface, and relays between QEMU and the
  packet socket.
- **Phase 3, the QEMU device** (`4473d6a31`, `63c8c5d76`, `c378e1d0e`):
  `reims-wlan-pci` with the synthetic AP inside the card (`reims-wlan-ap`),
  its qtest, and the fork-table row. vendor/qemu's pin moved to `026b7a52`
  (branch `usb-bt-hci`), which carries both devices.
- **Phase 4, reims-ctl** (`6786ff4e9` `--wifi host` and a start that runs the
  helper; `884a186c9` relay-only at first; `08132529d` bakes the guest's
  driver into the OpenCore image; `cc265b584` `--wifi-bridge br0`, the guest
  riding the host's bridge instead of its NAT; the lifecycle family
  `4b94247cb`/`c84f8bea6`/`f9d6d08df`/`ee6293d4b`/`5fa4596f8`/`d736457fe`:
  Wi-Fi never blocks a start, a failed start ends its helper, a vif of its
  own that lives no longer than the VM, no vif left behind). The chain also
  carries the Bluetooth lifecycle fixes found while Wi-Fi and BT ran
  together: the host keeps the adapter until the VM needs it back
  (`3fb1eb230`), handback compares the adapter's real sysfs path
  (`f72658cb2`), a start that cannot open Bluetooth says so in the run's log
  (`03f5d0455`), and `549ab325d` gives `bt-hci` suspend retries while
  `reims-wlan-pci` leaves a stopped VM alone and migrates its join.
- **Phase 2, the guest driver** (AirportMtkWlan `reims-pv`, vendored as
  `guest/prebuilt-wlan`; the chain's `guest:` commits name each kext commit):
  the join path (match_bss verdicts logged, the dwell sweep run for a pending
  join, `end_scan` gating, `S_INIT` scan kick), the panic hunt (the
  `free_allnodes`/`ic_bss` use-after-free, mbuf segment lengths, zeroed
  nodes, the `m_defrag` XNU-KPI corruption), node-ref and TX-slot fixes,
  background scans that keep the link, AWDL over the ring (`da2aa073a`), the
  companion-skywalk ack (`9fc3b661a`), `setAwdlMacAddress` so AWDL window
  starts flow (`c8f03e38c`), the channel answers as `hal_mwx` gives them
  (`f0a40169b`, `3c9e60d13`, `cbeeb0de9`), action frames fed to the core's
  learner (`2aed31d22`), rejection naming, ring logging and whole-frame
  dumps (`3e6cdd7d0`, `afa97d9f2`, `3cfa32909`, `e0687794e`), the
  spec-correct 16-byte radiotap TX header (`0ef8e6df2`), and ACKs heard on
  the air counted as the PV radio's TX status (`5cd7b8d12`).
- **The helper's air discipline**: filter both ways, own only reims vifs
  (`54ff69c9e`), the TX allow-list covering every Wi-Fi Direct social channel
  Canada allows without DFS (`1dcf5fff5` — the lead that moved Wi-Fi Direct
  discovery, which lives on the social channels), channel coalescing, vif
  healing.
- **State: working.** *Measured* on the same machine: the guest scans the
  synthetic BSS repeatably alongside the real neighbours;
  `networksetup -setairportnetwork` associates, DHCP leases, the link holds
  active across airportd's twenty-second background scans, and ICMP from the
  guest reaches the gateway and the internet at zero loss over minutes —
  through the NAT and through the bridge against the router's DHCP
  (192.168.4.0/22), IPv6 SLAAC included. The BSS is open: WPA2/WPA3 over the
  air was dropped on purpose (decision log, 2026-12-15) — a real LAN lease
  rides `--wifi-bridge` instead.

### The waypoints

- `steelbrain/awdl-action-pad` (`e0687794e`, 48 commits up): the chain as far
  as the AWDL action-frame diagnostics — named rejections, byte dumps, whole
  rejected frames, the ring log the watcher reads.
- `steelbrain/awdl27` (`de5c39e74`, 50 up): two more — AWDL frames the host
  driver padded for alignment are accepted (`58b3b17fb`), and the PV driver
  delivers received AWDL data to `awdl0` (`de5c39e74`).

Both are ancestors of the tip; nothing waits on them.

### steelbrain/awdl-identity — independent radio identities (Dec 18, 5 commits; merged into `wifi-radio-spike` Dec 19 as `51ae0b474`)

- `7ba8fb595` prototypes independent host radio identities for AWDL: the
  helper registers a station and an AWDL identity on managed netdevs of the
  host phy, QEMU maps the operation to BAR0 0x40–0x58, and the guest's AWDL
  runs under its own MAC while infrastructure keeps the station's. Its
  evidence and gates are in `docs/awdl-identity.md` on that branch: *measured*
  on MT7921K/C6, 5/5 directed action completions to each registered identity,
  0/5 to unrelated and removed addresses, station preservation through AWDL
  rotation; inbound no-DS data remains unverified (C6 rejected the
  submission).
- `229b25e0b` and `43ebd2cb8` record two experimental-packaging facts (the
  QEMU packaging needs `reims-vgpu-compile` beside the executable; the test
  guest keeps auto-login on). `5cae92752` removes the injection-stall
  watchdog that fired on a blind counter. `c891aa5ca` adds `--hide-infra`:
  real access points' discovery withheld from the guest on request.
- Its vendor/qemu is `bf6b0d4c70` (the local PV AWDL identity bridge) with a
  deliberate uncommitted SSID isolation (`reims` → `RWLP-LAB` in
  `reims-wlan-ap.h`).
- **State, from the branch's handoff record** (HANDOFF.md, untracked in its
  worktree): Stage 1 — stable schedule tracking — **met on channel 149**:
  sync enabled ~50 s after boot, window tracking ~66 s, 32/32 window matches,
  a brief stale re-lock in ~1 s, two real peers audible and fresh, guest MI
  requests climbing. Stage 2 — genuine service discovery — **unresolved**:
  *measured* one-directional AirDrop discovery, the guest visible on the
  iPhone but the iPhone not visible on the guest (`native=unnamed`,
  `PeerNameMatched=No`, `MIAirDrop=No` despite a PTR decoded). Stage 3 —
  transfer — **not started**. A known regression: the guest infra-roams onto
  the real AP `RWLP-LAB`, bgscan stops deferring once the window goes stale,
  the radio hops {6, 44, 149} and AWDL dies (ActiveChannel=0); recovery is a
  cold restart. Zero-body action frames remain unexplained. Crafted monitor
  injections were seen byte-intact by another local packet socket — host byte
  transparency, *not* over-the-air proof.

## The merge of Dec 19 — the in-flight work lands on `wifi-radio-spike`

The in-flight helper work was committed as a WIP snapshot (`dcd4d1906`:
the TX anchor AP vif, the 900 ms channel settle, the stats line, the kext
rebuilt at `4cca6bf`), and `steelbrain/awdl-identity` merged on top as
`51ae0b474`. The identity branch turned out to be the committed, evolved
form of the same work, so the resolution kept it throughout:

- the TX anchor with `Monitor::heal_anchor` — the AP the firmware transmits
  under, restored when a host wifi daemon re-types it to station (*measured*:
  NetworkManager + wpa_supplicant re-type every anchor ~40 ms after birth;
  the heal is checked at creation and on the accounting tick);
- `CHANNEL_SETTLE` (900 ms): a synced AWDL guest hops every TBTT (~51 ms);
  chasing that recreates lands the radio on whichever hop was queued last
  and deaf everywhere else, so the helper follows only settled requests;
- the host interface taken administratively down for the run and restored
  as found on release (`--host-iface`), the standalone pin-matrix probe
  (`REIMS_WIFI_STA_TEST`), `--hide-infra`, the independent radio identities,
  and the injection-stall watchdog removal its measured ESP32-C6 evidence
  documents (tx_packets is blind to monitor injection; a watchdog on it
  recycles healthy vifs and only silences the guest);
- the BSSID-aware RX filter, whose unit test
  `group_data_reaches_the_guest_only_for_the_bss_it_joined` is in the merged
  tree (*measured* 2026-12-18: the join completed on the air yet the guest
  kept 169.254.x because the DHCP OFFER was filtered at the AWDL BSSID).

The snapshot's one unique piece survived the resolution: the TX-failure
diagnostics — frame control, action category and a hex dump per refused
frame, once a second, beside the five-field stats line. The merge's QEMU
pin is `bf6b0d4c70` (the local PV AWDL identity bridge); the main
checkout's module store fetched it across and checked it out.

Verified on the merged tree: the helper crate's 21 unit tests green,
`cargo fmt --check` and `cargo clippy --all-targets` clean, the QEMU
rebuild at `bf6b0d4c70` with its 4 qtests green, and the cold boot clean
(below).

### The verification boot of Dec 19

The merged tree's own pieces — the `build/qemu` QEMU at the new pin, the
merged tree's `ReimsGraphics.rom`, the merged helper — cold-booted the
identity session's guest (reflink clones of its disks; the boot script lives
at `~/.cache/reims-mergeboot/boot-merged-tree.sh`). The live identity run
had to yield the radio — it is the host's only one: its VM took an ACPI
power-down (macOS ignored it; SIGTERM after a 60 s grace), its helper
released the radio on SIGTERM, and every leftover vif went with it.

The boot, display on — `reims-vgpu: window shown: display 0` even under
`-display none`, the library opening its own window per display:

- macOS 26.7.1 (25G241) boots; every kext loads (Graft, RgfxGate,
  ReimsGraphics, MtkBtGraft, AirportMtkWlan); no `reims-vgpu: fatal` line
  in the run's log;
- `en1` and `awdl0` both active; the helper relays both ways on ch 149
  (rx and tx climbing, `dropped 0`) and follows the guest's own channel
  requests — a scan hop to 6 and back was followed, the settle keeping the
  radio from chasing every TBTT (the `awdl0` ifa status field later reads
  `inactive` while the cluster holds — the ring's `lk=4` and `ioreg`'s
  `FollowingMaster` are the measure, not that field);
- the snapshot's TX anchor carried the guest's frames (the helper's tx
  climbing, the guest's `TxAttempts` climbing) with no refused-frame
  diagnostics in the helper's log;
- the kext's ring reaches window tracking ~82 s after boot, samples locked
  on 149 (`ch=149 ok=1 ... lk=4`), and hears real peers over the air
  (action RX at rssi −45, 73 of 256 candidates submitted);
  `MtkAwdlFollowingMaster = Yes`, the guest's MI requests climbing — the
  identity session's healthy profile, reproduced on the merged tree;
- Bluetooth, hot-added the way `reims-ctl` does it (the host adapter's
  usbfs file through QMP `getfd`, then `device_add usb-bt-hci`): the guest
  enumerated it (MediaTek Inc. Wireless_Device, 13D3:3568) and bluetoothd,
  with MtkBtGraft loaded, took it as an external dongle — State: On,
  Chipset: SRS_7922, the host adapter's own address and firmware revision
  (HCI Revision:2411), scanning a paired iPhone already; `device_del`
  gave the adapter back to btusb and `hci0` came back on the host. The
  Dec 12 profile, reproduced on the merged tree.

Two host facts the boot script now carries: the repo tree's filesystem is
nosuid, so the kernel ignores file capabilities there at exec — the helper
runs from a copy under `~/.cache`, setcap'ed where they take; and the
guest's `disk.qcow2` is an overlay on `disk.pre-149.qcow2` by relative
path — the two clone together or the VM refuses to start.

What stays uncommitted, deliberately:

- the SSID isolation (`reims` → `RWLP-LAB` in
  `include/hw/net/reims-wlan-ap.h`), uncommitted in the awdl-identity
  worktree's QEMU checkout — the local experiment's own SSID, not part of
  the merge;
- the `steelbrain/c6-scan` worktree's diff: a snapshot older than both the
  identity branch and the merge — everything it holds is in the merged tree
  in more evolved form. A cleanup candidate, not a source of lost work.

The guest kext repo (`~/Source/AirportMtkWlan-upstream` and its worktrees)
is not part of this repo's merge: `reims-pv` @ `4cca6bf` (the AWDL data pump
transmits on radios without completion reports) is vendored through the WIP
commit's `guest/prebuilt-wlan`; `reims-pv-swkey` (channel-6-only scans,
bench) and `steelbrain/c6-dwell` (drain pending PV receive frames before
leaving each scan channel) are not vendored and wait on a guest build and a
boot.

### The sync of Dec 19 — `origin/master` merged into `guest-radio`

The same day, ahead of the master landing and on the owner's ask, the
branch was synced with master: `origin/master` (`85d71eb02`) merged into
`guest-radio` as `209661a39`, a merge commit — no rebase, no force-push.
The two lines edited different files — master's window-plane and queue
work, its reims-ctl changes and its new `reims-vgpu-bt-arbiter` and
`reims-vgpu-wireless` crates against the chain's own radio integration —
and the conflicts were the few places they met:

- runtime.rs's stop region: the union keeps the chain's stop order
  (`stop_qemu`, `wifi::stop_radio`, the Bluetooth give-back,
  `usb::hold_ios` last) with master's progress callback, and master's
  `collapsible_if` became a let-chain, the house style;
- install-ctl.sh: master's reworded restore description and its
  `usb_hold_rule` flow, inside the chain's `on_host` single-sudo write,
  with its wifi-radio clause;
- bluetooth.rs: the chain's test initializers take master's new
  `vm::UsbDevice.serial` field;
- vendor/qemu: kept at the chain's pin `bf6b0d4c70`; master's QEMU
  advance reconciles at the landing, with boots;
- Cargo.lock: master's, with the metal2vulkan pin at master's
  `1d75f200c1`; the chain's only lock delta was write-back noise.

The merged tree was checked on this Bazzite host, builds in the
`bazzite45` container: reims-ctl and reims-restore green — fmt, clippy
and 617 tests — and `cargo xtask check` reached 4421 tests, 4418
passed, 173 skipped, 3 failed. The three are this host's own properties,
not the merge's: every file the failing tests read is byte-identical
between the merged tree and master — their own files, the graphics code
under test, the Vulkan platform and the wire constants alike — so
running them on the merged tree is running master on this host, and each
failed again run alone. One is a test of a drop that cannot be written,
whose doc asks for "a user other than root": the check ran as root, whose
writes the mode it stages does not refuse. One is the per-device check of
the contexts' VA range: this box's NVIDIA driver (620.85.02, RTX 3060
and RTX 5060 Ti) places host memory's device addresses inside
`[2^46, 2^47)`, where every device named in `buffer.rs`'s "A pinned
address" measured absent. One reads the table's blue one code below the
pass's, the ledger's documented NVIDIA rounding. [lessons.md](lessons.md)
records the trap.

### The merged tree's cold boot — Dec 19, after the sync

The sync's owed boot ran the same evening. Ahead of it, the 19:30 run —
a boot of the identity guest on the pre-merge artifacts, which predated
the sync — was stopped on the owner's word, releasing the host's only
radio (phy4, under wlo1) and leaving its logs as the comparison
baseline, kept under `prev-1930/`.

The boot script (`~/.cache/reims-mergeboot/boot-merged-tree.sh`)
cold-booted the identity session's guest — reflink clones of its disks —
on the merged tree's pieces. QEMU had to be rebuilt (`make && make
qemu`): the standing binary predated the merge, and the merged
`reims_vgpu.h` grew 362 lines, so the library QEMU links statically had
to be the merged tree's; the rebuilt binary's build stamp reads
`v11.1.0-4065-gbf6b0d4c70`, the chain's QEMU pin. The helper needed no
rebuild — its workspace is the chain's own, zero diff from chain tip to
merge — and the ROM's bytes were unchanged. The OpenCore clone's kext
set was refreshed from the merged `guest/prebuilt` by the repo's
`opencore-add-kexts.sh`: the merge rebuilt the three reims kexts,
RgfxGate carrying the Metal bundle inside it, while the image's radio
kexts, untouched by the merge, stayed.

The boot, display on — `reims-vgpu: window shown: display 0`:

- macOS 26.7.1 boots; all five kexts load (Graft, RgfxGate, MtkBtGraft,
  AirportMtkWlan, ReimsGraphics); zero `reims-vgpu: fatal` lines across
  the run's three logs;
- `en1` active on the synthetic BSS at RSSI −30, SNR 65; `awdl0` up; the
  helper relays both ways on ch 149 — rx 9661, tx 573, `dropped 0` —
  follows the guest's own channel requests (hops to 44 and 6 and back
  to 149) and answers its eleven identity requests;
- the degradation profile is the baseline's `metal2vulkan-degrade-*`
  set (25 of its 26 codes reached; the unreached one,
  `device-rounded-resolve`, is a rounded resolve this run never
  performed), plus 47 codes the merged library carries that the baseline
  did not — runtime (`rt-*`, `heap-trim-*`, …) and decode counters,
  none a failure or a death;
- no AWDL peer was heard in the run's window (`cachedPeerCount:0`
  throughout): the M6 gate's open territory, unchanged by the merge.

The stop followed the established procedure — the ACPI power-down via
QMP (accepted, ignored by the guest), SIGTERM after the 60 s grace, the
helper's SIGTERM releasing the radio: phy4 back to wlo1 alone, every
vif gone. The round's disk clones went with it; the logs stay
(`~/.cache/reims-mergeboot/`).

The master landing — local `master` fast-forwards to the branch, the
QEMU pin reconciles — stays its own step.

### The radio's own boot and the clipboard proof — Dec 19 night into Dec 20

What the cold boot above left owed was the radio's own proof: one VM
carrying all three devices — the display, `reims-wlan-pci`, and the
host's `hci0` — booted cold and used against the owner's iPhone
(iPhone17,1). It ran from 23:35 into the morning, and Universal
Clipboard passed both ways, first try.

The pieces (kept, with the test window's log slice, under
`~/.cache/awdl-identity-vm/clipboard-evidence-1220/`): the owner's
live identity guest `IdentityPV` — its own disk, not a clone, for the
devices already paired on it; the identity session's QEMU (its Dec 19
18:46 binary at the chain's `bf6b0d4c70` pin — this boot tests the
radio, not the merged library, whose boot is the record above); and
the chain tip's helper, capped at `~/.cache/reims-mergeboot/`, run
`--vm identitytest --no-ap`: this host has no hostapd, so the join BSS
that flag covers stayed down. The anchor is not that BSS — the
monitor's own start brings the firmware's TX anchor up regardless
(`radio.rs`), and the run did have both its vifs. The guest joined
nothing and needed to: the test rides the guest's AWDL identity and
Bluetooth, not a network. Ahead of the boot the OpenCore image's
`AirportMtkWlan` was redeployed from HEAD's prebuilt (`28129b05…`,
v2.4.3), the previous image kept as `opencore.pre-head-kext-12192330.qcow2`.

In the guest, as every boot checks it (measured): Graft 0.4.0,
MtkBtGraft and AirportMtkWlan 2.4.3 loaded; `en1` up and `status:
active` at a self-assigned address; `awdl0` up; Bluetooth State On,
SRS_7922 over USB, the host's hci0 given to the VM for the run.

The test, 07:00:02 to 07:01:41 (measured, the guest's `log stream` of
sharingd, rapportd and useractivityd):

- **VM to iPhone**: `Paste V2 Requested from remote 39CC0FC1-…` (the
  iPhone's CLink identity), then the guest's own `pbsize: 1593,
  payload size limit: 10240` → `Pboard is small enough to send via
  BTLE payload` → `Pasteboard Sent Info`;
- **iPhone to VM**: `Received pboard available advertisement` → type
  info `Requesting complete: 2911 bytes, error: (null)` → payload v2 →
  `Requesting complete: 5604 bytes, error: (null)` → `PBData came with
  stream request, was a small pboard`;
- about them, the Continuity machinery whole over the emulated radios:
  the `continuity.encryption` IDS exchange at 07:00:06, `Handoff
  active for device` at 07:01:10, `Successfully decrypted advertisement
  (sharing flags + advertisementPayload)` at 07:01:39.

The finding is what carried them. Both rides were rapportd's `P2P
transport over BLE` — the BT-paired companion link — taken on the
guest's own size rule (`pbsize 1593 ≤ 10240`): items under the BTLE
payload limit never needed more. The AWDL data transport never formed
(measured): `rapportd` cycled `stateChange cnx state no transport`
through the night and no AWDL association with the iPhone appeared.
The guest beaconed and its radio followed its 136 channel requests all
night (120 on 149, 13 on 44, 3 on 6) and met no peer; the helper
refused 11898 guest frames at transmit against the 7486 it sent — its
filter's refusal of frames whose addresses are not the guest's, and
queue bursts — and the clipboard never noticed. So Universal Clipboard
stands proven end to end, the one Apple feature at that bar, and M6's
AWDL association stays the open gate untouched by this run: what the
clipboard needed of the radios, Bluetooth alone carried.

The VM and its helper were left running when this record was written.

## What is proven, and what is not

Proven (measured on the runs named above):

- Bluetooth: headphones paired and played through the VM on the host's
  adapter.
- Wi-Fi infrastructure: join, DHCP, zero-loss internet through NAT and
  bridge, link held across airportd's scans; the guest sees the synthetic
  BSS repeatably.
- Universal Clipboard guest↔iPhone over the emulated radio: re-proven
  both directions in the radio's own boot of Dec 20, above. Small
  items ride the BT-paired companion link there; the 2026-12-15 run
  recorded an AWDL transfer path, and the Dec 20 run formed no AWDL
  transport. This is the one Apple feature that works end to end today.
- AWDL Stage 1 on channel 149: stable schedule tracking, 32/32 window
  matches, ~1 s re-lock.
- Host byte transparency of the injection path (local packet-socket capture;
  not over-the-air proof).

Not proven, or open:

- Over-the-air delivery and hardware ACKs — local capture does not
  establish either.
- Two-directional AirDrop discovery (Stage 2): the asymmetry above, name
  resolution failing despite a decoded PTR.
- AirDrop transfer (Stage 3): not completed; `PeerBa*`, `RxDataUnicast`,
  `PeerTxSamples`, `WindowAirDropPTRFirmwareSent` are the watch points.
- iPhone Mirroring: does not work yet (the guest is signed into iCloud, which
  it requires).
- The infra-roam collapse (guest roams onto `RWLP-LAB`, radio hops, AWDL
  dies) and the zero-body action frames.
- Inbound no-DS data, real retune latency, real-peer interoperability,
  repeated bidirectional transfers.
- WPA2/WPA3 over the air: dropped deliberately, not broken.
- Continuity beyond Universal Clipboard, and Mirroring: no dedicated work
  yet — they stand on AWDL, so Stage 2/3 gate them.

## Where things live

| what | where |
|---|---|
| this repository's branches | `bluetooth-host` (pushed to `fork/bluetooth-host`; an ancestor of the chain), the Wi-Fi chain on `guest-radio` (main checkout, clean, merged through `51ae0b474`; renamed from `wifi-radio-spike` on Dec 19, then `steelbrain/guest-radio` to `guest-radio` so both repositories' branches match, pushed to `fork/guest-radio`) and `steelbrain/c6-scan` (worktree `~/.cache/reims-c6-scan`, dirty — its diff superseded by the merge), waypoints `steelbrain/awdl-action-pad` (worktree `~/.cache/reims-worktrees/awdl-pad`) and `steelbrain/awdl27`, `steelbrain/awdl-identity` (worktree `~/.cache/reims-awdl-identity`, merged; its QEMU checkout holds the uncommitted SSID isolation) |
| the guest kext source | `github.com/nplourde/AirportMtkWlan` (upstream v2.4.3 + `hal_pv`), locally `~/Source/AirportMtkWlan-upstream` (owner's reference, `reims-pv` @ `4cca6bf`) with worktrees `~/.cache/awdl-identity-guest` (`steelbrain/awdl-identity` @ `d5d568d`), `~/.cache/awdl-pv-swkey`, `~/.cache/mtk-c6-dwell` |
| the vendored guest sets | `guest/prebuilt-wlan` (AirportMtkWlan + hal_pv; `sources.toml` records the build and every fix), `guest/prebuilt-bluetooth` (MtkBtGraft) |
| QEMU | the `vendor/qemu` submodule, branch `guest-radio` (renamed from `usb-bt-hci` on Dec 19 and pushed to `nplourde/qemu-reims-vgpu`, so the tree's pin `bf6b0d4c70` resolves from the remote; the SSID-isolation experiment stays uncommitted and local) |
| the plan and the spikes | `~/.claude/plans/make-a-plan-for-polymorphic-puppy.md` (Track B plan, phases, decision log, the AWDL run history), `spikes/wifi/` (Phase 0 runbook) |
| the experiment's own records | `docs/awdl-identity.md` (on `steelbrain/awdl-identity`), HANDOFF.md (untracked, in that worktree), `/tmp/opencode/` tools and logs (scratch: `airsniff`, `injtest`, `ringpull.py`, `deploy-kext.sh`) |
| the test guest | `IdentityPV` under reims-ctl; the deployed kext lives in `opencore.qcow2`'s ESP (`/EFI/OC/Kexts/AirportMtkWlan.kext`), so a fresh disk overlay chained on `disk.pre-149.qcow2` preserves it; auto-login on, never headless |

## Next steps (as recorded in the identity branch's handoff)

1. AirDrop on "Everyone" (not Contacts Only) on the iPhone, AirDrop open in
   the VM window and on the iPhone; watch whether the guest starts
   recognizing the iPhone's AirDrop PTR.
2. Recheck both repositories' HEADs and the live guest counters before
   trusting any saved state; the deployed kext answers via
   `ioreg -r -w0 -c MtkAWDLInterface`, the ring via `ringpull.py`.
3. Diagnose the one-directional discovery on a stable run: does the guest
   receive the iPhone's service advertisement, and why does name resolution
   fail; separate local MI parsing from remote peer advertisements.
4. If the infra-roam collapse recurs when AirDrop opens, fix the scan/bgscan
   vs AWDL-window conflict as its own commit with tests
   (`MtkPvRadio.cpp` `getAwdlChannel` and the announcement TX;
   `MtkAwdlInterface.cpp` schedule/evidence, `refreshChannel`'s reset, the
   announcement and PTR gates); avoid a peer-following reset loop.
5. On transfer: watch `PeerBa*`, `RxDataUnicast`, `PeerTxSamples`,
   `WindowAirDropPTRFirmwareSent` for a completed small transfer.
6. Require genuine service discovery, then a small successful AirDrop
   transfer, before declaring the goal complete. Never claim hardware ACK or
   interoperability from local packet-socket capture.

## Dec 20 — the transfer's missing guest identity

The owner observed the VM on the iPhone and the iPhone in the VM, with the
VM briefly disappearing and reappearing on the phone. This is two-way
discovery observed, not yet a stable discovery or successful transfer.
After the transfer tap the guest had queued 46 IPv6 unicasts, received zero
unicast data frames, and recorded no block-ack setup request.

The immediate outbound blocker is measured at the guest/helper boundary.
The guest's AWDL address was `b2:32:c7:e7:78:b2`; the helper rejected an
action frame with that transmitter while its registered identities were
`[Some(02:87:fa:f1:64:2a), None]`. QEMU's AWDL staging, enable and request
sequence registers were all zero. The guest nevertheless reported
`MtkAwdlDevActive=Yes`.

The loaded kext UUID, `E90885E5-9E95-3E09-857F-6115DE73395C`, matches the
committed `guest/prebuilt-wlan` binary. Reading that binary's
`MtkPvRadio::setAwdlMacAddress` shows a local-state-only implementation,
not the newer source's register writes and helper acknowledgement. Thus
the source's identity implementation was not what this boot ran. The
identity fix must be built and deployed before treating a missing peer
response or the synthetic-BSSID data gates as the transfer's first blocker.
Evidence is kept locally under
`~/.cache/awdl-identity-vm/airdrop-evidence-1220/identity-blocker`.

The experiment launcher is
`~/.cache/awdl-identity-vm/restart-identitypv.sh`. It starts the diagnostic
helper, uses the archived QEMU binary with a checked hash and an explicit
ROM directory, attaches Bluetooth after guest startup, and checks guest
Bluetooth state, address and loaded firmware. Capturing QEMU's command
line alone missed dynamically attached Bluetooth; using a mutable build
path also failed to preserve the experiment's binary. An AWDL identity
mismatch is logged separately and keeps the VM alive for diagnosis,
rather than tearing down an interactive discovery test at a startup
deadline.

The experiment's replacement kext was then built from the clean guest
source at `d5d568d`, with `AWDL=1 AIRPORT_OS=tahoe`, on the guest's Xcode
26.5 (17F42). All `tests/awdl/test-*.py` passed; the fresh source archive
needed its `build/` directory created before the MCU-timeout test could
make its temporary directory. The built UUID is
`B5E190D3-7B69-3918-B29F-583DCA93FAF3`, SHA256
`bfca142732b6eeaf110ad71dfe1ec73fa0282f00a21f2b6e6bc78b8bdd405725`.
Its disassembly contains the identity register writes and acknowledgement
reads missing from the old prebuilt. An extracted-function test also
passed invalid-address/capability refusal, pending and successful enable,
MAC rotation, disable, stale-sequence refusal and failed-acknowledgement
refusal. This is a host-side model test, not a hardware rotation proof.

After backing up `opencore.qcow2` as
`opencore.pre-identity-handshake-1220.qcow2`, `opencore-add-kexts.sh`
replaced only AirportMtkWlan in a new image; `qemu-img check` passed before
installation. The cold boot loaded the new UUID and Bluetooth came on.
The helper registered AWDL `12:eb:c4:6f:5b:84` in its second slot and
created `reimsiden258ci1` with that address, matching guest `awdl0`.
Startup exercised disable/re-enable (requests 16, 17 and 18 went from
enabled to empty to enabled, each status 0). The observed helper stats
then had `tx 234 dropped 0`, unlike the old kext's increasing transmitter
refusals. These verify registration, not peer delivery or a completed
transfer. The guest's sync state still changes during startup; a fresh
AirDrop attempt with this kext is the next gate. Build, tests, disassembly
and boot evidence are under the local `identity-handshake-build` directory
beside `identity-blocker`. This deployment changes the experiment's
OpenCore image, not the committed prebuilt set.

The owner's next iPhone-to-VM attempt failed. With the new identity active
the helper observed data transmitted by guest AWDL
`12:eb:c4:6f:5b:84` to iPhone AWDL `ca:a4:de:30:a2:4b`, on
`00:25:00:ff:94:73`, with no helper TX drops. Guest AWDL unicast RX stayed
zero. The other BSSID in the data diagnostics,
`68:4a:76:24:d3:c6`, belonged to infrastructure frames with ToDS/FromDS
set and the station address, not a measured iPhone AWDL data link.
Consequently the earlier hypothesis that a real peer necessarily uses its
own MAC as the data BSSID is not established by this trace; widening the
data gates on that basis is premature.

The diagnostic was extended to include group-addressed AWDL vendor actions
by sender/subtype and ACKs by receiver identity. It does not change frame
acceptance. The iPhone's broadcast vendor actions were observed at subtype
16 with the fixed AWDL BSSID. An ACK has no source address and cannot alone
attribute a completion to that iPhone. The trace at
`round-logs/identity-radio-peer-actions-1220.log` is the next setup and
acknowledgement diagnostic; the transfer remains unverified.

A three-packet guest `ping6 -n -c 3 -I awdl0
fe80::c8a4:deff:fe30:a24b` then resolved the peer's scoped address and sent
three probes, with zero replies and zero guest AWDL unicast RX. The guest
kept AWDL enabled and the helper's TX-drop count stayed zero. The new
diagnostic observed the iPhone's broadcast actions, but no ACK-to-AWDL
class in that capture interval. Absence from this monitor capture is not
proof that the hardware sent or received no ACK: peer delivery and radio
completion remain the next diagnostic, rather than a file-transfer or
cryptographic-protocol change. `identity-handshake-build/peer-ping.txt`
keeps the probe and counters.

The hardened helper — a retune EBUSY is a line in the log, not the run's
end, and the NM exclusion is re-asserted every tick — held ch 149 for over
eleven minutes on the IdentityPV VM, anchored by an open AP (Security:
None, -30 dBm, same room). The AWDL data plane verified up and stable
across the round: `IPv6Enabled` and the queues enabled, `st=4 run=1` on
the ring the whole window, window epochs advancing (158), and
`DataLinkDowns` pinned at the cumulative 13 the earlier retune storm
left. The guest's TX reached the air: the helper's `data from guest`
count rose to 36 across the round, and the iPhone's broadcast vendor
actions reached 847 — the guest kext's peer-candidate frame count matches
the helper's air count exactly, so the relay delivers them.

Guest AWDL unicast RX stayed zero, and a controlled `ping6 -c 6` to the
peer's derived address `fe80::c8a4:deff:fe30:a24b` drew no reply and no
NDP resolution — the same result the earlier three-packet probe to that
address got. The EUI-64 address derived from the iPhone's randomized AWDL
MAC remains an unconfirmed target, not a verdict on the data plane.

The M6 asymmetry persists on this run: the guest tracks the iPhone
(`ca:a4:de:30:a2:4b chan=149 arpa=1`) but `native=stale`,
`PeerNameMatched=No` and `MIAirDropPTR=0`, so discovery is not yet
bidirectional with a resolved name. Window timing jittered:
`GapReanchors` rose from 2 to 18 and `RxWhileSyncOff` reached 945. M7
transfer stays unverified, and its gate sits behind M6's: the next step
is a fresh AirDrop attempt with this kext and the peer-delivery /
radio-completion diagnosis, on a run where the guest resolves the
iPhone's name.

## Dec 20, evening — the guest is on the air; the data link is the blocker

The evening's run kept the retune fixes alive — the helper's
`0821f7401` (restore both radio identities after a failed retune) and
`9e49a280b` (cancel stale radio hops the guest asks to leave), on
`steelbrain/awdl-retune-identities`, over the kext's `f2c4a38` (report
programmed AWDL window channels, skip idle slots) — and corrected three
readings of the afternoon.

**The guest transmits.** The helper's air-log counters for
`action/data from guest` are stale for the guest's own broadcast frames;
a direct `tcpdump` on the host's monitor vif — invoked without the
`timeout` wrapper that breaks passwordless sudo — shows the guest's AWDL
address `6a:46:9d:d1:12:86` transmitting Vendor Action#0 broadcasts at
about 13/s on channel 149, alongside the phone's announcements. The
afternoon's "silent guest" read was the diagnostic, not the air.

**Idle turns sync off; waking the guest restores it.** With the guest
idle — zero power assertions — the stack disables AWDL sync, and
`TxQueued`/`AwStartPosted` stop climbing with it. `caffeinate -dimsu`
(needs no sudo) restores `UserIsActive=1`, and with it sync and the
advertisement: `MIAirDropPTR=1`, `MIServicesCurrent=9`, `MiSent`
climbing — 15,423 at 21:40 to 16,969 at 21:54 EST, `TxQueued` in
lockstep and no interface flapping. Keeping the guest awake is a
legitimate test condition, not a workaround. Two diagnostics read wrong
and are set aside: `MtkAwdlConfig.getAWDL_SYNC_ENABLED=0` is the call's
result code (success), not the enabled value, and `RadioSyncActive` is
only ever written `false`. The guest's announcement masterIndication
flag `00` (against the phone's `03`) is likely correct — the guest
follows the phone as master — and is not a bug on its own.

**The blocker is the data link, not announcement TX.** At 21:54 EST,
sync requested and the advertisement climbing: `IPv6UnicastQueued=239`,
`IPv6UnicastFirmwareSent=0`; `DataLinkDownReason="sync disabled"`,
`DataPauses=1` and `DataLinkDowns=6` frozen although sync is back on.
The window never settles into Eligible: `WindowState` oscillates
"window tracking" ↔ "collecting samples" (`windowEvidence.samples < 8`),
`WindowDeferred` climbs (13,600 at 21:54), and the channel mismatch
stands — `MasterChannel=6`, `FollowingMaster=Yes`, `ActiveChannel=149`.

*Corrected in "Dec 20, late night": the data link had recovered.
`IPv6UnicastFirmwareSent` reads 0 always — the PV radio makes no TX
completion reports — and `DataLinkDowns` climbs with every idle sync-off
cycle; the phone's frozen ACKs were the guest's AWDL identity stuck
cleared at the radio, not a stalled link.*

The probes separated the phone's identities decisively: `da:ec:c1:0e:7a:7f`
answers ACKs 85/90 at 0.4–1.5 ms; `ca:a4:de:30:a2:4b` answers 0/90 —
dead, though the guest still carries it as a stale candidate (`age_ms`
over 36 minutes). The live phone is a fresh sync peer (`frames=23810
sync=23810 arpa=1 age_ms=290` at 21:54), but the kext resolves no name
for it (`native=unnamed`, `PeerNameMatched=No`); the guest's sharingd
runs its discovery pipeline — validated endpoints, browse client
updated — with the contents redacted (`<private>`), and a transfer
attempt from the phone stayed at "Waiting…" with no acceptance popup in
the VM. Under the neighbouring APO storm on channel 149 (RTS/CTS at
-25 dBm, ~200 fps) action frames get ACKed and plain data never, which
blocks a clean probe of the data path until the air is quiet.

M6's one-way side is achieved: the guest is discoverable on the phone
while it is awake, its advertisement measured healthy end to end.
Two-way discovery with a resolved name is still open, and M7's
transfer gate sits behind both. The open threads: why the data link
does not resume after sync (`syncIPv6State`, `MtkAwdlInterface.cpp`
~1567), the identity flap (the guest's AWDL MAC answers some identity
requests and `None` others), and the Waiting-vs-Eligible window gate.

## Dec 20, late night — the identity flap, confirmed

The data path was never the blocker. With the guest awake and sync on,
the ring drains to completion (`SkywalkAccepted` = `RadioQueued` = 512,
no pause latched), and the phone ACKed 153 frames in lockstep — then
froze while the guest's data kept climbing. `MtkAwdlDataLinkDowns` had
been climbing all along (7 → 8 in four minutes, 9 by the stop), reason
"sync disabled": the stack cycles AWDL sync off and on with idle, and
each cycle re-registers the guest's identity through
`syncHardwareMac`.

The trace found the desync there. The PV radio's `setAwdlMacAddress`
is submit-once, poll-on-next-call: a fresh submit writes the kick —
the helper's identity set updates at kick time — and returns
`NotReady`; `Success` only when the state already matches or a pending
request polled and confirmed. The disable path cleared its bookkeeping
only on `Success`, so a submitted disable left `hardwareMacActive`
true and `appliedHardwareMac` at the wanted MAC, and the enable path's
early return on that stale bookkeeping never resubmitted: the helper's
identity stuck cleared while the interface believed it registered, and
the host's air filter dropped every guest frame until the next disable
cycle. The measured window: 1819 lines of helper log with guest TX
gone and no KICK lines in it.

The fix (kext `0dd5a4e`, the kext repo's `steelbrain/awdl-identity`,
unpushed) makes the identity follow the channel, not the data plane:
sync-off windows no longer clear it — announcements stay gated by the
stack's sync flag and data by `ipv6Enabled`, so a registered identity
across a sync-off window transmits nothing — and the disable path
clears its bookkeeping on every return but `Success`, symmetric with
the enable path, so an enable arriving before the confirmation
resubmits instead of early-returning. Both parts are needed: either
alone leaves the flap or the channel-loss desync.
`tests/awdl/test-identity-registration.py` extracts `syncHardwareMac`
and the radio's `setAwdlMacAddress` against a fake helper that takes
the kick at submit: the identity stays registered across eight sync
cycles, a channel-loss disable clears bookkeeping at once, and the
enable after it resubmits. The old code fails the rig's invariant at
the measured stuck state.

Built in the guest's tree, deployed to IdentityPV's OpenCore image
(binary `cb4d95eb…`, backup
`opencore.pre-identity-sticky-0dd5a4e.qcow2`) and restarted through
the one launcher. The live retest confirms the fix: the restarted
guest, with a fresh identity `c6:aa:a0:ec:24:3a`, registered once at
boot and was never cleared — the old round's log showed 10 Some / 9
None-cleared after registration over 23 requests, the new round holds
its registration with `MtkAwdlDataLinkDowns` at 0 (the old kext reached
9) and the helper's air filter dropping nothing (`dropped 0`) while
the phone's action frames climb on channel 149. A 15-minute sampler
(22:48–23:03 EST, every 20 s) found the identity registered and
`DataLinkDowns` at 0 in all 45 samples. Of the evening's open
threads: the data link's non-recovery is retracted — it had recovered;
the identity flap is confirmed, fixed and verified; the
Waiting-vs-Eligible window gate stays open.

**Discovery is gated by Bluetooth, and the phone lists the guest
without any data reaching it.** The guest's sharingd starts its AirDrop
Bonjour server only when it hears a sender's AirDrop BLE advertisement
("Found BLE device", "Device in everyone mode", "Starting AirDrop
Bonjour Server") and stops it when that goes away — measured: boot at
22:46:17, first start 22:49:41, stop 22:57:20, restart 22:59:07 with the
phone's picker open. The phone listed the guest about 45 s after that
restart. This is the delay after each boot: the guest advertises
AirDrop on AWDL only once its Bluetooth is up and has heard the phone's
picker. The guest's `RxDataUnicast` stayed 0 throughout (multicast 3 →
4), so the listing needs no phone → guest unicast.

**The transfer still waits, and no unicast crosses in either
direction.** A send from the phone to the listed guest stayed at
"Waiting…" with no notification in the guest: the helper's monitor saw
no frame addressed to the guest and no ACK to it, and `RxDataUnicast`
stayed 0. The guest's own unicast (104 frames, a TCP/IPv6 segment among
them) went to `ca:a4:de:30:a2:4b`, a second, unrelated iPhone nearby in
Everyone mode — not the owner's phone, which is `da:ec:c1:0e:7a:7f`. The
evening's read of `ca:a4…` as the owner's phone's dead identity was
wrong: it is that other phone, and it never ACKs the guest either. With
announcements and a little multicast arriving from both phones and no
unicast either way with either phone, the window gate — the phones not
taking the guest as available when they would transmit, and the
guest's unicast not landing in theirs — is the leading suspect for
M7. No probes go to the unrelated phone.

**The air capture during a send.** `tcpdump` on the helper's monitor
vif needs no password (`sudo -n /usr/bin/tcpdump`, with `-Z nicolas` so
the capture can write into the user's directories). Two captures on
channel 149: 30 s idle (23:05) and 120 s across the owner's send
attempt (23:06:33–23:08:33, 104,092 frames, none dropped).
- The guest is on the air: 1055 PSFs and 453 MIFs in the 120 s, and
  394 data frames, 160 of them unicast TCP/IPv6 to the unrelated
  iPhone (the guest's AirDrop window checking a receiver it listed),
  none ACKed.
- The owner's phone sent 838 frames, every one a broadcast MIF. No data
  frame at all, no frame addressed to the guest, no ACK to the guest:
  the phone never opened a data exchange with the guest, not even an
  mDNS query.
- Nothing addressed the guest from any transmitter.

**How the guest's announcements differ from the phone's**, read from
the raw TLVs of a full-length capture (`-s 0`, 15 s at 23:27; Wireshark's
decoder stops at the guest's HT TLV and hides the rest, and the first
captures' 512-byte snap length cut the guest's 961-byte MIFs before
their last TLVs, so neither is to be trusted here):

| TLV | phone MIF | guest MIF | guest PSF |
|---|---|---|---|
| 4 sync, 18 channel sequence, 12 data path, 17 VHT, 21 version, 6 service params, 24 election v2 | yes | yes | yes |
| 5 election (v1) | yes | **no** | **no** |
| 20 sync tree | no | yes | yes |
| 7 HT capabilities | 9 bytes, `00006f001fffff0000` | **4 zero bytes** | **4 zero bytes** |
| 16 arpa, 2 service records (`_airdrop` PTR/SRV) | yes | yes (6 records, 961 bytes) | no |
| 33 (undecoded) | yes | no | no |

Two differences stand. The guest sends no election v1 TLV: the kext
strips TLV 5 from the OS's templates and rebuilds only v2
(`buildAnnouncement`, `include/HAL/MtkAwdlAnnouncement.hpp`). And every
guest frame carries an all-zero, 4-byte HT TLV where the phone's is 9
bytes of real capabilities. That HT TLV is the OS's own: the kext copies
TLV 7 from the sync-frame template unchanged, and the template already
holds it zeroed (`MtkAwdlTemplateTlv7 = "len=4 hex=00000000"`) beside a
VHT TLV that does advertise capabilities (`bf0c02008003feff0000feff0000`)
— the stack builds it from the driver's capability answers, so the
driver tells the OS it has VHT but no HT. Either difference could make
the phone treat the guest as a peer it does not exchange data with: an
AWDL peer's data rates come from its HT/VHT TLVs, and the phone sends
both election versions. *An earlier read of the first captures, that
the guest's MIF carried no election TLV at all, was the snap length's
cut.* The earlier read that the guest lacked the phone's
service records is retracted: its MIFs carry arpa and the `_airdrop`
records. The guest's channel sequence offers channel 149 in all 16
slots, against the phone's 149/6/off pattern, which a peer may take as
always available and which is not by itself a fault. These are the
next things to fix, measured one at a time against the phone's
behaviour (first data frame from the phone to the guest).
