# Project log — the guest's radio

The tracker for the project, and the record of what verifies what. The
narrative — what each branch did, commit by commit — is [radio.md](radio.md);
this file holds the objectives, the milestones, the tasks, and the
verification, for past, current and future work. It is updated as the work
moves; the branches' own commits stay the record of the code.

## Objective

**Bluetooth and Wi-Fi working on the x86-64 macOS guest, with AirDrop,
Continuity and Mirroring working.**

What "working" means for each piece — the acceptance bar a milestone must
clear:

| piece | done means |
|---|---|
| Wi-Fi, infrastructure | the guest joins, leases, holds the link across airportd's background scans, and reaches the internet (NAT or the host's bridge), repeat after repeat, without a panic |
| Bluetooth | the guest's bluetoothd drives the host's adapter; a pairing and audio play through the VM |
| AWDL | the guest's `awdl0` tracks a real peer's schedule on the air, in both directions |
| AirDrop | discovery both ways with a real iPhone, then a completed transfer |
| Continuity | the peer features behave — Universal Clipboard today, the rest after AirDrop |
| Mirroring | iPhone Mirroring shows the phone in the guest (the guest is signed into iCloud, which it requires) |

Standing rules this log inherits from [AGENTS.md](../AGENTS.md):

- **A boot is the only check of what guests choose.** Unit tests never see
  which code a guest's frameworks pick from the device's answers; every
  guest-side claim ends at a cold boot of the real guest.
- **A claim is tagged measured or read from code**; an untagged claim is not
  verified. Local packet-socket capture proves host byte transparency, never
  over-the-air delivery.
- **Every merge ends green**: the tree passes what the tree before it passed.
- The VM always runs with its display, never headless, with auto-login on, so
  the guest reaches its desktop and its screen can be checked. A boot holds
  the GPU it boots on and never overlaps GPU work.

## Verification vocabulary

| tag | what it is |
|---|---|
| unit | a named test in `crates/reims-wifi-radio` (21 at the committed tip; its own workspace, built in the `bazzite45` container), or in the library workspace |
| qtest | vendor/qemu's device tests (`tests/qtest/reims-wlan-pci-test.c`; 4 — radio, control, ap, identities; the identities test came with the identity bridge pin `bf6b0d4c70`, re-run green on the merged tree after its rebuild) |
| guest suite | the kext repo's tests in the guest (47 Python tests at the last recorded pass, per the identity-session archive below; Ruby needs `RUBYOPT=-EUTF-8`) |
| boot | a cold VM on the host's radio, checked in the guest (`log show`, `ioreg` counters, `netstat -m`) and at the host's air |
| measured | a number taken from a run and recorded (docs, the plan file, the identity-session archive below) |

## Milestones

| # | milestone | status | landed | verified by |
|---|---|---|---|---|
| M1 | Bluetooth: the host's adapter in the guest | **done** | 2026-12-12 | boot |
| M2 | Phase 0 spikes: can the MT7921 be our fake radio | **done** | 2026-12-13 | measured |
| M3 | Wi-Fi infrastructure: join, lease, internet | **done** | 2026-12-15 | unit + qtest + boot |
| M4 | AWDL plumbing: the kext answers, the ring, data to `awdl0` | **done** | 2026-12-15 | unit + qtest + boot |
| M5 | AWDL schedule tracking (Stage 1) | **met on channel 149** | 2026-12-18 | measured, in a boot |
| M6 | Two-way AirDrop discovery (Stage 2) | **open** — one-way achieved Dec 20 evening: the guest is discoverable on the phone while awake, its advertisement measured healthy; the phone is not yet surfaced on the guest with a resolved name, and the data link is stalled | — | gate: both sides, stable run |
| M7 | AirDrop transfer (Stage 3) | **in progress** — AWDL data plane verified up and stable Dec 20 (guest TX confirmed on air); transfer still unverified, gated on M6 discovery (the guest does not resolve the iPhone's name) | — | gate: a completed transfer |
| M8 | Continuity beyond Universal Clipboard | **partly done** — clipboard works | 2026-12-15 | boot + feature check; re-proven both ways 2026-12-20 |
| M9 | iPhone Mirroring | **open** | — | gate: mirrored screen seen |
| M10 | Integration: the branches land with their checks | **radio chain done** — merged on the radio chain (2026-12-19), every check it reaches green including the cold boot; the chain's branch is now `guest-radio` (renamed from `wifi-radio-spike`; matching the QEMU branch's name); master landing deferred | 2026-12-19 | AGENTS.md checks + cold boots |

## Past work

### M1 — Bluetooth (branch `bluetooth-host`, Dec 12)

Tasks, all committed: the QEMU fork taken with `usb-bt-hci` (`7a5c0606e`);
`reims-ctl set VM --bluetooth host` (`8e36ddf99`); the adapter handed to QEMU
over usbfs with no root broker, after the systemd-broker experiment
(`a9d72f3cb`, `2138d9372`); host prep from containers — groups, udev rule,
`min_ttl` (`77ad13a4e`); `MtkBtGraft` in the OpenCore image, the old image
kept (`d846d2c93`); the lifecycle fixes found while Wi-Fi and BT ran together
live on the Wi-Fi chain (`3fb1eb230`, `f72658cb2`, `03f5d0455`).

Verification: **boot**, *measured* on macOS 26.7.1 (25G241) with an MT7921K
(0e8d:0608, firmware 20260224): bluetoothd takes the adapter as an external
dongle (SRS_7922); Bluetooth headphones paired and played through the VM.
Without `MtkBtGraft` bluetoothd took an internal Broadcom's path and stayed
dead — the plugin is the gate, and the boot shows it.

### M2 — Phase 0 spikes (Dec 13, `spikes/wifi/`)

Tasks: the monitor-mode runbook, the radiotap injector (`wlinject`), the
three ACK methods (`5dce20ce4`).

Verification: *measured* — a plain monitor-injected frame to an unknown peer
gets no hardware ACK; only an associated / STA-known MAC is answered. That
finding is why the design keeps the guest's MACs registered in the firmware,
and why the ACK counting of M4 exists. The plan's honest risk list (S2 could
kill the approach) was retired by this measurement and by the C6
sender-completion evidence of the identity work (M5).

### M3 — Wi-Fi infrastructure (the Wi-Fi chain, Dec 13–15)

Tasks: the helper scaffold (`2a04511af`) — a monitor vif of its own per VM,
never the host's interface; the QEMU device and its synthetic AP
(`4473d6a31`, `63c8c5d76`), with the uplink fix for an unassociated BSS
(`026b7a5267` in vendor/qemu); `reims-ctl --wifi host` and the helper's
lifecycle (`6786ff4e9`, `884a186c9`, `4b94247cb`, `c84f8bea6`, `f9d6d08df`,
`ee6293d4b`, `5fa4596f8`, `d736457fe`); the kext baked into OpenCore
(`08132529d`); bridge riding (`cc265b584`); the guest driver's join path and
the panic hunt (the `guest:` commits of the chain, kext `reims-pv`); the
helper's air discipline (`54ff69c9e`, `1dcf5fff5`, `0ef8e6df2`).

Verification: unit tests in the helper crate; the QEMU qtest for the rings,
the redial, the association and the bridge; **boots**, *measured*: the guest
scans the synthetic BSS repeatably, `networksetup -setairportnetwork`
associates, DHCP leases, ICMP to the gateway and the internet at zero loss
over minutes — through the NAT and through the bridge against the router's
DHCP (192.168.4.0/22), IPv6 SLAAC included — and the link holds across
airportd's twenty-second scans. No panic since the `m_defrag` fix (Dec 14),
`netstat -m` steady (code review 2, recorded in the plan file). The BSS is
open by decision: WPA2/WPA3 over the air was dropped 2026-12-15, a real LAN
lease rides `--wifi-bridge` instead.

### M4 — AWDL plumbing (Dec 15, the chain's AWDL commits)

Tasks: the kext answers that let AWDL exist — `setAwdlMacAddress`
(`c8f03e38c`), the channel answers as `hal_mwx` gives them (`f0a40169b`,
`3c9e60d13`, `cbeeb0de9`), the companion-skywalk ack (`9fc3b661a`); AWDL over
the ring (`da2aa073a`), data to `awdl0` (`de5c39e74`), padded frames accepted
(`58b3b17fb`); the diagnostics ladder — rejections named, logged, dumped
(`3e6cdd7d0`, `afa97d9f2`, `3cfa32909`, `e0687794e`); ACKs heard counted as
TX status (`5cd7b8d12`).

Verification: unit + qtest + **boots** across runs 19–26 (recorded in the
plan file): the "Did not get AW start event" warnings gone, window starts
posted (1,744 in run 26), MI records decoded, AirDrop PTRs queued (286),
window tracking reached at 46.8 s with 32/32 candidate matches. Transfer
success was not yet tested — that is M7.

### M5 — AWDL schedule tracking, Stage 1 (branch `steelbrain/awdl-identity`, Dec 18)

Tasks: independent host radio identities for AWDL (`7ba8fb595`, wire and
BAR0 documented in `docs/awdl-identity.md`); the watchdog removal
(`5cae92752`); `--hide-infra` (`c891aa5ca`); the guest side in the kext repo
(`~/.cache/awdl-identity-guest`, `steelbrain/awdl-identity` @ `d5d568d`:
software crypto, the identity prototype, the standalone parked-scan fix,
standalone channel 149, action-frame categories, Block-Ack setup).

Verification: *measured* in boots on channel 149 — sync enabled ~50 s after
boot, window tracking ~66 s, **32/32 window matches (100%)**, a brief stale
re-lock in ~1 s, two real peers audible and fresh, guest MI requests
climbing. C6 sender-completion: 5/5 directed action completions to each
registered identity, 0/5 to unrelated and removed addresses. The ≥75% Stage 1
gate is met. The channel-6 run (4/10 matches) is superseded by the approved
standalone-149 experiment; inbound no-DS data remains unverified (C6
rejected the submission).

### M8, partly — Universal Clipboard (Dec 15)

*Measured*: Universal Clipboard works guest↔iPhone over the emulated radio —
the BTLE announcement + AWDL transfer path is functional (decision log, plan
file). The one Apple feature that works end to end today.

## Current work (in flight, 2026-12-20)

### The radio chain merged (M10, landed 2026-12-19; branch `guest-radio`, then `wifi-radio-spike`)

The in-flight helper work was committed as a WIP snapshot (`dcd4d1906`:
the TX anchor AP vif, the 900 ms channel settle, the stats line, the kext
rebuilt at `reims-pv` @ `4cca6bf`), and `steelbrain/awdl-identity` merged
on top as `51ae0b474`. The identity branch is the committed, evolved
superset of the same work — the anchor with its heal against a host wifi
daemon's re-type, the settle, the host interface taken down for the run,
the pin-matrix probe, `--hide-infra`, the independent identities, the
watchdog removal — and the resolution kept it throughout, keeping the
snapshot's one unique piece: the TX-failure diagnostics (frame control,
action category, hex dump). The QEMU pin moved to `bf6b0d4c70` (the local
identity bridge); the main checkout's module store fetched it across.

Verified on the merged tree, all of it green: 21/21 helper-crate unit
tests, `cargo fmt --check` and `cargo clippy --all-targets` clean, the QEMU
rebuild at the new pin with its 4 qtests, and the cold boot of `IdentityPV`
(display on, auto-login, the identity run's disks as clones): macOS 26.7.1
boots with every kext loaded, `en1` and `awdl0` active, the helper relaying
both ways on ch 149 and following the guest's own channel requests, the
kext's ring reaching window tracking with real peers audible and
`MtkAwdlFollowingMaster = Yes`, Bluetooth hot-added over the merged
`usb-bt-hci` taken by the guest as an external dongle (SRS_7922) and given
back to the host on removal, and no `reims-vgpu: fatal` line. The
narrative is in [radio.md](radio.md), "The merge of Dec 19".

Two bookkeeping notes from Dec 19: the chain's branch was renamed from
`wifi-radio-spike` to `guest-radio` — the objective's own words, and the
name the QEMU branch carries, so both repositories match — and carries
into the master landing; earlier narrative keeps the old name. And
`bluetooth-host` was checked against the chain the same day:
it is already an ancestor (62 commits behind the tip), so merging it is a
no-op — its work has been in the chain since the Wi-Fi chain was built on
it.

The same day the work went to the fork, on the owner's ask: the chain
pushed to `nplourde/reims-vgpu` (origin,
`steelbrain/reims-vgpu`, refuses nplourde's pushes, so the fork is where
the work lives until the master landing), and the QEMU work with it — the
submodule's branch renamed from `usb-bt-hci` to `guest-radio` and pushed
to `nplourde/qemu-reims-vgpu` at the tree's pin `bf6b0d4c70`, so the
remote carries the whole verified tree and a clone's `git submodule
update` resolves. The earlier "the experiment stays local" decision ends
there for the committed work; the SSID-isolation hunk stays uncommitted
and local, as recorded above.

### The sync of Dec 19 — `origin/master` merged into `guest-radio`

On the owner's ask, the same day: `origin/master` (`85d71eb02`) merged
into `guest-radio` as `209661a39` — a merge commit, no rebase and no
force-push — so the branch carries master's window-plane and queue work,
its reims-ctl changes and its new `reims-vgpu-bt-arbiter` and
`reims-vgpu-wireless` crates beside the chain's own radio integration.
The two lines edited different files; the conflicts were the few places
they met: runtime.rs's stop region (the chain's stop order with master's
progress callback), install-ctl.sh (master's restore description and
`usb_hold_rule` flow in the chain's `on_host` write), bluetooth.rs's test
initializers (master's `vm::UsbDevice.serial`), the QEMU gitlink (kept at
the chain's `bf6b0d4c70`; master's `6770eb319` reconciles at the landing)
and Cargo.lock (master's, metal2vulkan at `1d75f200c1`). The resolution
is in the commit message; the narrative is in [radio.md](radio.md), "The
sync of Dec 19".

Verified on the merged tree on this Bazzite host: reims-ctl and
reims-restore green (fmt, clippy, 617 tests), and `cargo xtask check`
reached 4421 tests — 4418 passed, 173 skipped, 3 failed. The three are
this host's own properties, not the merge's: every file the three tests
read is byte-identical to master's, each failed again run alone, and each
is a property of this box's NVIDIA driver (620.85.02) or its root
environment ([lessons.md](lessons.md) records them). The guest kext-set
checks (`make -C guest test`) need a Mac and did not run here; the sync
brought master's guest kext and bundle changes into the tree, so the
merged tree's cold boot was owed before the landing. It ran that evening
on rebuilt artifacts and passed — window shown, all five kexts loaded,
zero `reims-vgpu: fatal` lines, the radio relaying both ways with no
drops; the record is in [radio.md](radio.md), "The merged tree's cold
boot".

### The radio's own boot and the clipboard proof (Dec 19–20)

The proof the cold boot did not carry — all three devices in one VM,
used against a real iPhone — ran the same night into Dec 20:
Universal Clipboard both ways at 07:00, VM → iPhone 1593 bytes and
iPhone → VM 5604, both `error: (null)`, over rapportd's BT companion
link; the AWDL transport formed none of the night, so M6 keeps its
open row exactly as it was. The narrative and the measured detail are
in [radio.md](radio.md), "The radio's own boot and the clipboard
proof".

### The one-way discovery milestone (Dec 20 evening, branch `steelbrain/awdl-retune-identities`)

The evening's run recorded M6's one-way milestone and corrected the
afternoon's read. Tasks, all committed: the kext's window-channel report
and idle-slot skip (`f2c4a38`, the kext repo's `steelbrain/awdl-identity`);
the helper's retune identity restore (`0821f7401`) and stale-hop
cancellation (`9e49a280b`), built, deployed with setcap and live-verified
through the one launcher (`restart-identitypv.sh`).

Milestone, *measured*: the guest is discoverable on the phone while it is
awake — `MiSent` 15,423 → 16,969 over 14 minutes, `MIAirDropPTR=1`,
`MIServicesCurrent=9`, and a direct `tcpdump` shows the guest's AWDL MAC
transmitting Vendor Action#0 broadcasts at ~13/s on channel 149 (the
helper's air-log counters are stale for those frames). The phone is a
fresh AWDL sync peer on the guest side (`da:ec:c1:0e:7a:7f`, 23,810 sync
frames, age 290 ms), but the kext resolves no name for it
(`PeerNameMatched=No`, `native=unnamed`), so two-way discovery with
resolved names is still open.

Three findings shape the next step. Idle turns sync off and `caffeinate
-dimsu` restores it — keeping the guest awake is a test condition, not a
workaround. The evening read the decisive blocker as the data link —
239 IPv6 unicasts queued, none sent to firmware, `DataLinkDownReason`
frozen at "sync disabled" although sync is requested — and the window
never settles into Eligible ("window tracking" ↔ "collecting samples",
`WindowDeferred` climbing), with `MasterChannel=6` against
`ActiveChannel=149`. The data-link half was corrected the same night
(see below): the link had recovered; the phone's frozen ACKs were the
guest's AWDL identity stuck cleared at the radio. The narrative and
the probe evidence are in [radio.md](radio.md), "Dec 20, evening — the
guest is on the air; the data link is the blocker", and "Dec 20, late
night — the identity flap, confirmed".

### The identity flap, fixed (Dec 20 late night, the kext repo)

The evening's "link never recovered" read was wrong. The data path was
proven healthy in the same trace — the ring drains to completion
(`SkywalkAccepted` = `RadioQueued` = 512, no pause latched), and the
phone ACKed 153 frames in lockstep before freezing — and the trace
found the real cause in `syncHardwareMac`: the PV radio's
`setAwdlMacAddress` is submit-once / poll-on-next-call, a submitted
disable returns `NotReady` with the helper's identity kick already
written, and the disable path cleared its bookkeeping only on
`Success`. The stale "still active" record let the next enable
early-return without resubmitting: the identity stuck cleared at the
radio while the interface believed it registered, and the host's air
filter dropped every guest frame until the next disable cycle. The
stack's idle sync cycles flapped the identity every cycle — measured:
`MtkAwdlDataLinkDowns` 7 → 8 in four minutes, a 1819-line silent
window, the phone's ACKs frozen while the guest's data climbed.

Fixed in kext `0dd5a4e` (the kext repo's `steelbrain/awdl-identity`,
unpushed): the identity now follows the channel, not the data plane,
and the disable path clears its bookkeeping on every return but
`Success`. `tests/awdl/test-identity-registration.py` pins the
identity across sync cycles and the stuck state's regression — the old
code fails the rig's invariant at the measured stuck state. Built in
the guest's tree, deployed to IdentityPV's OpenCore image (binary
`cb4d95eb…`, backup `opencore.pre-identity-sticky-0dd5a4e.qcow2`) and
restarted through `restart-identitypv.sh`. The live retest confirms:
the restarted guest registered its fresh identity once and was never
cleared — 1 Some / 0 None after registration, where the old round
showed 10 Some / 9 None over 23 requests — with `MtkAwdlDataLinkDowns`
at 0 (the old kext reached 9) and the helper's air filter dropping
nothing; a 15-minute sampler found it registered in all 45 samples.

The retest also timed discovery: the guest's sharingd starts its AirDrop
Bonjour server only on hearing the phone's AirDrop BLE advertisement, so
after each boot the guest appears on the phone only once its Bluetooth
is up and the phone's picker is open — about 45 s after the trigger,
with no phone → guest unicast needed. The M7 send still stayed at
"Waiting…": no unicast crossed in either direction, and the guest's own
unicast went to `ca:a4:de:30:a2:4b`, an unrelated iPhone nearby (the
evening's "dead identity" of the owner's phone, misread).

An air capture across the owner's send (`sudo -n /usr/bin/tcpdump`
needs no password; 120 s, 104,092 frames) shows the owner's phone sent
only broadcast MIFs: no data frame, nothing addressed to the guest. It
never opened a data exchange. Compared TLV by TLV from the raw bytes of
a full-length capture, the guest sends no election v1 TLV (the kext
rebuilds only v2), and every guest frame carries an all-zero 4-byte HT
TLV where the phone's carries 9 bytes of capabilities — the OS builds it
so in its template from the driver's capability answers, beside a VHT
TLV that does advertise. (A first read, from captures whose 512-byte
snap length cut the guest's 961-byte MIFs, had the MIF missing its
election TLVs; it carries them.) The guest's MIFs carry arpa and the
`_airdrop` records, so the earlier "missing service records" read is
retracted. The HT capabilities and the v1 election TLV are the next
fixes, each measured by whether the phone starts sending data to the
guest ([radio.md](radio.md), "The air capture during a send").

### What remains open

| task | where | state | verification still owed |
|---|---|---|---|
| SSID isolation (`reims` → `RWLP-LAB`, `include/hw/net/reims-wlan-ap.h`) — the local experiment's own SSID, never pushed | the awdl-identity worktree's QEMU checkout | uncommitted, deliberate | none — local experiment |
| Guest kext branches not yet vendored: `reims-pv-swkey` (channel-6-only scans, bench), `steelbrain/c6-dwell` (drain pending PV RX before leaving each scan channel) | the kext repo's worktrees | written | guest build + boot |
| Identity experiment's open gates: Stage 2 diagnosis (M6) | merged tree + identity-session archive below | committed work; Dec 20 evening: M6 one-way achieved; late night: the data-link read retracted, the identity flap confirmed and fixed (kext `0dd5a4e`), discovery shown to be BLE-gated, and the phone's send measured to open no data exchange — the guest sends no election v1 TLV and its HT TLV is zeroed (radio.md) | see M6 below |
| Cleanup: the `steelbrain/c6-scan` worktree (its diff superseded by the merge) and the `steelbrain/radio-docs` worktree (redundant after the docs merge) | `~/.cache` | waits for the owner's cleanup | none |
| Master landing: `origin/master` is merged into `guest-radio` (`209661a39`), so landing fast-forwards local `master` to the branch and reconciles the QEMU pin (the tree's `bf6b0d4c70` against master's `6770eb319`) | this repository | deferred by decision | the full check on the landing tree (the guest kext-set checks need a Mac) |

## Future work

### M6 — Two-way AirDrop discovery (Stage 2)

Tasks, in the order the identity-session archive below records them:

1. iPhone's AirDrop on "Everyone" (not Contacts Only); AirDrop open in the VM
   window and on the iPhone; watch whether the guest recognizes the iPhone's
   AirDrop PTR.
2. Recheck both repositories' HEADs and the live guest counters before
   trusting saved state; the deployed kext answers via
   `ioreg -r -w0 -c MtkAWDLInterface`, the ring via `ringpull.py`.
3. Diagnose the asymmetry on a stable run — the guest is visible on the
   iPhone, the iPhone not visible on the guest (`native=unnamed`,
   `PeerNameMatched=No`, `MIAirDrop=No` despite a PTR decoded): does the
   guest receive the iPhone's service advertisement, and why does name
   resolution fail; separate local MI parsing from remote peer
   advertisements.
4. If the infra-roam collapse recurs when AirDrop opens (the guest roams onto
   `RWLP-LAB`, bgscan stops deferring, the radio hops {6, 44, 149}, AWDL
   dies), fix the scan/bgscan vs AWDL-window conflict as its own commit with
   tests — `MtkPvRadio.cpp` `getAwdlChannel` and the announcement TX;
   `MtkAwdlInterface.cpp` schedule/evidence, `refreshChannel`'s reset of
   learned peers, the announcement and PTR gates. Avoid a peer-following
   reset loop; preserve associated behavior.
5. Explain the zero-body action frames: their station SA, broadcast BSSID and
   zero body differ from our AWDL builders; source attribution is unproven.

Gate: a stable run with discovery measured **both ways** — the iPhone sees
the guest, the guest sees the iPhone with names resolved — and no roam
collapse. Never claim interoperability from local packet-socket capture.

### M7 — AirDrop transfer (Stage 3)

Tasks: on a run that passes M6, watch `PeerBa*`, `RxDataUnicast`,
`PeerTxSamples`, `WindowAirDropPTRFirmwareSent` for a completed small
transfer; then repeated bidirectional transfers.

Gate: a small AirDrop transfer completed and measured, then repeated. The
identity session's rule stands: require genuine service discovery, then a small
successful transfer, before declaring the original goal complete.

### M8 — Continuity beyond Universal Clipboard

Tasks: after M6/M7, walk the Continuity features (handoff and the rest) on
boots; each gets its own check. Gate: the features behave in a boot, with
the guest signed into iCloud as today.

### M9 — iPhone Mirroring

Tasks: iPhone Mirroring with the guest signed into iCloud (which it
requires). Gate: the mirrored screen observed at the guest, never headless.

### M10 — Integration: the branches land

Done 2026-12-19: the landing order — everything on the radio chain except
`steelbrain/awdl-identity` was already an ancestor of `wifi-radio-spike`;
the identity branch merged on top as `51ae0b474`, the QEMU work pushed to
the fork the same day (its branch renamed to `guest-radio`, so the tree's
pin resolves from the remote; the SSID-isolation hunk stays uncommitted
and local). Every check the
merge reaches is green: the helper crate's unit tests, clippy and rustfmt
in its workspace; `make qemu` and the 4 qtests at the new pin; the cold
boot with its display — recorded in [radio.md](radio.md) and the task
table above. `make check-ctl` and `cargo xtask check` are not reached (the
merge touches neither reims-ctl nor the library); the prebuilt kext sets'
checks need a Mac. Windows tests never hold a merge. Boot each guest cold
and fail on any `reims-vgpu: fatal` line.

Remaining: the owner's AirDrop-send attempt on this VM (its next step, the
guest rebooted — its disks are intact); then the master landing
as its own step — fast-forward local `master` to `origin/master`,
a real merge of the chain, the full checks on the landing tree (the guest
kext-set checks need a Mac).

Gate: every merge green on its tree, each guest cold-booted with the change.

### Deliberately not planned

- **WPA2/WPA3 over the air**: dropped 2026-12-15 (decision log) — the BSS
  stays open, a real LAN rides `--wifi-bridge`. Reopening it is the owner's
  call, and it starts from scratch: RSNIE elements, PSK/SAE key management
  and a four-way handshake in both QEMU's AP and the guest's net80211.

## Risks carried forward (from the plan's honest list)

- **Throughput will be far below bare metal**: no A-MPDU, every frame
  injected in software; tens of Mbps is the realistic target.
- **Single channel 149**: iPhones on a 2.4 GHz network meet AWDL on 6 too —
  supporting 6 means a second synthetic AP setting (the `reims-pv-swkey`
  bench explores channel-6-only scans).
- **The identity experiment's constraints hold**: standard nl80211 netdevs
  only — no kernel modules, supplicants, associations, credentials or raw
  MCU commands; disposable guest overlays; the QEMU experiment stays local.

## Identity-session archive — former HANDOFF.md

Consolidated on Dec 19 from
`~/.cache/reims-awdl-identity/HANDOFF.md`, so that untracked file can be
deleted without losing any of its contents. The complete source follows
verbatim in the block below, including its historical instructions and
saved-state claims; it is a record, not a fresh verification or an override
of today's host and repository rules.

The current milestones, tasks and verification above take precedence:

- The committed identity and QEMU work has since merged into `guest-radio`
  and been pushed to the forks. Only the uncommitted local QEMU experiment
  stays local; the archive's blanket no-push statements predate that decision.
- The guest HEAD `d821864` is the archive's saved checkpoint; M5 above
  records the later `d5d568d`. Recheck HEADs and deployment before resuming.
- The SSID-isolation header is `include/hw/net/reims-wlan-ap.h`, not the
  archive's `hw/net/reims-wlan-ap.c`; the local diff also touches
  `hw/net/reims-wlan-pci.c` and `hw/net/trace-events`.
- The identity run is stopped. The subsequent merged-tree cold boot passed
  and its disposable clones were removed; logs remain under
  `~/.cache/reims-mergeboot/`. Saved launch commands and counters below
  describe the earlier identity session, not a currently running VM.
- This host has no passwordless agent account. A sudo step that prompts for
  a password stops and is reported; no password workaround is authorized.
  Build host binaries in `bazzite45`, run them on the host, and recheck the
  availability of scratch tools before using the saved commands.

### Complete original handoff (historical)

````markdown
# AWDL identity / AirDrop handoff

## Original goal

Register independent station and AWDL MAC identities through guest kext →
QEMU `reims-wlan-pci` → Linux radio helper / physical MT7921K, then demonstrate
AirDrop discovery, synchronization, and transfer with a nearby real peer.

## Progress

- Identity plumbing and the standalone parked-scan channel fix are deployed.
  Guest `awdl0` is up; standalone channel queries now succeed in parked S_SCAN.
- Latest live observations (cold-restarted run on ch 149): sync enabled ~50 s
  after boot, window tracking ~66 s, 32/32 window match (100%),
  ActiveChannel=149; two real peers audible and fresh (`ca:a4:de:30:a2:4b`,
  `0e:f0:fe:17:f3:df`, both arpa=1); guest MI requests climbing.
- RX diagnostics are armed. Earlier `0xe00002d8` rejections were sync-off
  refusals, not malformed-frame failures (seen again this run before sync).
- Stage 1 (stable schedule tracking, ≥75% match) is MET on channel 149:
  window tracking holds, a brief stale re-locks in ~1 s. The earlier
  channel-6 run (4/10 matches, cycling collecting/low-agreement/stale) is
  superseded by the approved standalone-149 experiment.
- A regression collapsed an earlier 149 run: the guest infra-roamed onto the
  real AP `RWLP-LAB` (two BSSIDs), bgscan stopped being deferred once the
  window went stale, the radio hopped {6,44,149}, and AWDL died
  (ActiveChannel=0, "no schedule", en1/awdl0 inactive). Recovery was a cold
  restart (VM stop, helper relaunch on 149, VM start); the deployed kext
  survived because it lives in `opencore.qcow2`'s ESP, not the guest overlay.
- User-reported one-directional AirDrop discovery: the guest was visible on
  the iPhone, the iPhone was not visible on the guest. Stage 2 (genuine
  service discovery) is unresolved and needs a stable run to diagnose.
- No successful AirDrop transfer yet (stage 3 not started). Local MI
  diagnostics do not establish the remote peer's AirDrop visibility.
- Crafted monitor injections were seen byte-intact by another local packet
  socket. This supports host byte transparency but is NOT independent proof
  of over-the-air delivery or hardware ACKs.
- Zero-body action frames remain unexplained. Their station SA, broadcast
  BSSID, and zero body differ from our AWDL builders. TX locking was inspected,
  but neither source attribution nor memory-order correctness is proven.

## Key decisions / constraints

- QEMU experiment stays local; never upstream its device changes or push.
- Standard nl80211 netdevs only: no new kernel modules, supplicants,
  associations, credentials, or raw MCU commands.
- Use disposable guest overlays, normal VM display (never headless), and keep
  auto-login enabled. Build kexts with Xcode inside the Tahoe guest.
- Preserve other worktrees and unrelated changes. Associated channel queries
  must continue reporting the BSS channel.
- Standalone channel 149 is approved and deployed: the user approved the
  standalone-149 experiment, committed as `d821864` on `steelbrain/awdl-identity`
  (3 files, +38/−30, all 12 `tests/awdl` pass). Not pushed. The associated
  branch is untouched.

## Modified files / saved work

- Reims branch `steelbrain/awdl-identity`, last recorded HEAD `c891aa5ca`:
  - `crates/reims-wifi-radio/src/main.rs`, `src/radio.rs`: helper identity/TX/RX
    work; `--hide-infra` committed in `c891aa5ca` (21 tests, fmt/clippy passed).
  - Prior watchdog removal: `5cae92752`.
- `vendor/qemu/hw/net/reims-wlan-pci.c` and related local device work:
  last recorded submodule commit `bf6b0d4c70`.
  `vendor/qemu/hw/net/reims-wlan-ap.c` has deliberate uncommitted SSID isolation
  (`reims` → `RWLP-LAB`). Current root status reports modified submodule.
- Guest worktree `/home/nicolas/.cache/awdl-identity-guest`,
  branch `steelbrain/awdl-identity`, last recorded HEAD `d821864`
  (standalone-149 experiment; tree clean, not pushed). Earlier identity
  commits: `f85fc2e`, `da189ce`, and the standalone parked-scan fix in
  `SimpleMtkWlan/hal_pv/MtkPvRadio.cpp`.
- Temporary tools:
  `/tmp/opencode/airsniff/src/main.rs` (rebind-safe capture),
  `/tmp/opencode/injtest/src/main.rs` (pattern injection).
  Capability-bearing executables live under `~/.cache/{airsniff,injtest}/`.
- Logs/tools: `/tmp/opencode/identity-radio.log`,
  `airsniff-correlated.txt`, `inj-airsniff.txt`, `ringpull.py`,
  `deploy-kext.sh`. Deployment payload: `/tmp/opencode/kext-awdl-fix/`.
- Guest tests previously passed: 47 Python tests; Ruby needs
  `RUBYOPT=-EUTF-8`. QEMU qtests previously 4/4.

## Exact next steps

1. Have the user set the iPhone's AirDrop to "Everyone" (not "Contacts Only")
   and re-open AirDrop in the VM window and on the iPhone (SSH-launched UI does
   not reach the logged-in GUI session). Then watch whether the guest starts
   recognizing the iPhone's AirDrop PTR.
2. Recheck both repositories' HEAD/status and live guest counters; do not
   assume the saved state still holds. Guest SSH:
   `ssh -p 2222 -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -i ~/.ssh/id_ed25519 nicolas@127.0.0.1`.
   Query `ioreg -r -w0 -c MtkAWDLInterface`; read the ring with
   `python3 /tmp/opencode/ringpull.py`. Preserve unfiltered snapshots.
3. Diagnose the one-directional discovery asymmetry on the stable run: whether
   the guest receives the iPhone's service advertisement and why name
   resolution fails (`native=unnamed`, `PeerNameMatched=No`, `MIAirDrop=No`
   despite a PTR decoded). Separate local MI service parsing from remote peer
   advertisements. Correlate peer RX, actual helper channel, schedule epochs,
   samples/matches, and state changes.
4. If the infra-roam/channel-hop collapse recurs the moment AirDrop is opened,
   investigate the guest scan/bgscan vs AWDL window conflict and land a fix as
   its own commit with tests: `MtkPvRadio.cpp:1427` (`getAwdlChannel`),
   `:1508` (announcement TX); `AirportMtkWlan/MtkAwdlInterface.cpp:900–1015`
   (schedule/evidence), `:1036` (`refreshChannel` resets all learned peers on
   channel change), `:1261–1355` (announcement and PTR gates). Avoid a
   peer-following reset loop; preserve associated behavior.
5. On transfer: watch `PeerBa*`, `RxDataUnicast`, `PeerTxSamples`,
   `WindowAirDropPTRFirmwareSent` for a completed small transfer.
6. Require genuine service discovery, then a small successful AirDrop transfer,
   before declaring the original goal complete. Stable schedule tracking
   (stage 1) is met on channel 149. Do not claim hardware ACK or
   interoperability from local packet-socket capture.

### Operational notes

### OpenCode-specific instructions

- Use the passwordless **agent account** for agent operations where available;
  do not request or embed the owner's password. Confirm the account name and
  connection details from the existing environment rather than guessing.
- Always start IdentityPV with its normal graphical display. Never pass
  `--headless`; SSH access is not a replacement for the guest window.
- Keep the disposable guest's auto-login enabled. Ask the user to open AirDrop
  in the VM window if SSH-launched UI does not reach the logged-in GUI session.
- Run experiments only on disposable disk overlays/copies, never the original
  guest disk. Start the radio helper before starting the VM.
- Preserve the owner's work in `~/Source/AirportMtkWlan-upstream` (read-only
  reference) and `~/.cache/reims-c6-scan`; do not reset or overwrite either.
- Keep QEMU changes local, and never push unless explicitly asked.
- Use `/tmp/opencode` for transient tools/logs and `~/.cache` for persistent
  worktrees, builds, and capability-bearing executables.

### Connection and lifecycle details

- Guest `/private/tmp/awdl-src` is gone after reboot; recopy host sources.
- Helper exits after client disconnect/idle. Restart helper before VM; socket:
  `/run/user/1000/reims-wifi-identitytest.sock`.
- Last helper invocation: `reims-wifi-radio --vm identitytest --channel 149 --no-ap --hide-infra`.
- The deployed kext lives in `opencore.qcow2`'s ESP
  (`/EFI/OC/Kexts/AirportMtkWlan.kext`), independent of the guest disk
  overlay; a fresh overlay chained on `disk.pre-149.qcow2` preserves it.
  `deploy-kext.sh` replaces the binary there (VM must be stopped).
- Cold-restart recovery: stop the VM, SIGTERM the helper, relaunch the helper
  on 149, then start the VM. Use when en1/awdl0 go inactive or the radio is
  stuck off-channel.
- VM launch:
  `REIMS_CTL_QEMU="$HOME/.cache/reims-awdl-identity/build/qemu/qemu-system-x86_64" bash /tmp/opencode/identity-ctl start IdentityPV --extra-args '-device reims-wlan-pci,radio=/run/user/1000/reims-wifi-identitytest.sock'`.
- Reapply `cap_net_admin,cap_net_raw+ep` after rebuilding helper; `/tmp` is
  nosuid. Guest sudo requires a password.
````
