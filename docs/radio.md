# The guest's radios: Bluetooth, Wi-Fi, AWDL and AirDrop

This is the single canonical document for the radio architecture, current
status, evidence, limits and references.

How an x86-64 macOS guest under QEMU gets Bluetooth, Wi-Fi, and the
Apple features built on them — AWDL (Apple Wireless Direct Link) and
AirDrop — on a Linux host. This is the architecture as the code stands
on the radio branches (`guest-radio` and the lanes off it). The compact
project tracker is [project-log.md](project-log.md), and the
user-facing behaviour of `--bluetooth host` and `--wifi host` is
[qemu.md](qemu.md)'s "x86-64 macOS guests: Bluetooth" and ": Wi-Fi".

Where a statement is checked against a run it says *measured*; the rest
is read from the code.

### Supported host and guest scope

The radio stack described here supports **Linux hosts only**. Windows
and macOS hosts are not supported for this radio integration; their
radio install/boot checks are out of scope, not pending release gates.
This does not change the graphics library's or VM manager's separate
cross-platform support policy.

The validated guest configuration is x86-64 macOS 26.7.1 with the
published AirportMtkWlan `e632c22` build, on the tested Linux/MT7921K
host. macOS is the guest OS, not the supported host OS. Passing the
offline guard tests inside a macOS VM establishes Python/bash
compatibility, not macOS-host radio support.

The Linux radio milestone, including the installed normal-launch and
packaging-guard validation, is complete at published `guest-radio`
`95c0c1f90`. The detailed checkpoint and remaining feature limits are in
[project-log.md](project-log.md).

## 1. Where things stand

| feature | path | state |
|---|---|---|
| Bluetooth | host USB adapter relayed by QEMU's `usb-bt-hci` | working: pairing and audio (*measured*) |
| Wi-Fi, infrastructure | `reims-wlan-pci` and its synthetic AP, NAT or host bridge | working: join, DHCP, IPv6, zero-loss traffic (*measured*) |
| Wi-Fi, real networks | through the real radio | listed; open networks only, WPA2/WPA3 deliberately not carried |
| Universal Clipboard | Bluetooth companion link | working both ways with an iPhone (*measured*) |
| AWDL | guest kext → `reims-wlan-pci` → `reims-wifi-radio` → the host's radio | on the air, synchronised with a real peer on channel 149 (*measured*) |
| AirDrop discovery | Bluetooth trigger, AWDL advertisement | the guest is listed on the iPhone, and the guest lists iPhones; on a fresh boot with the §6.4 advertising shim the guest was listed about 30 s after the picker opened, against 3½ minutes before it (*measured*) |
| AirDrop transfer | QUIC over UDP/IPv6 on AWDL | works both ways with confirmed receipt. Phone to VM: photo bulk (UPLOAD → decompression success) 1.71 s, awdl0 received +2,685,755 B. VM to phone: awdl0 transmitted +7,590,444 B over 19.4 s (~3.1 Mb/s), receipt confirmed. Final cold-boot small-item retest also passed (§6.4). |
| Handoff | guest Continuity services over the radio integration | works both ways with an iPhone (*measured*): phone → VM continued apple.com into the VM's Safari, and VM → phone continued example.com from the VM's Safari through the App Switcher tile onto the iPhone; discovery, invocation and completion recorded separately, receiver-confirmed on each side (2026-12-24, the `95c0c1f90` stack, guest image renewed with the validated radio payloads) |
| Continuity Camera | iPhone presence over the Continuity stack; the capture payloads carried by the radio integration | Take Photo and Scan Documents both deliver from an iPhone into the guest with confirmed, readable results (*measured*): the photo arrived as a full-resolution JPEG and the document scan as a corrected one-page PDF, both inserted into TextEdit, reopened and byte-verified (2026-12-24, the `17a4e31a4` stack). The guest's offer appeared only with its `com.apple.mediacontinuityd` agent running, which had not started by itself that boot. Webcam use is not validated |
| iPhone Mirroring | guest/device platform eligibility and session support | eligibility not assessed; AirDrop does not establish support |
| Other Continuity | feature-specific guest services and prerequisites | not validated; no blanket support claim |

### Radio prebuilt packaging guards

`python3 -I -B guest/tools/radio_prebuilt.py` checks both external radio
sets without a Mac toolchain or network access. `cargo xtask check` runs
it and its synthetic-fixture tests; `scripts/install-ctl.sh` runs it
before embedding the sets into reims-ctl, including with `--skip-qemu`.
It requires a full source commit and build command, hashes every
packaged output (including Info.plist and set.toml), rejects missing or
unrecorded files and symlinks, and compares the manifest, bundle identity,
architecture and Mach-O UUID with the record. The validated executables
are not rebuilt or changed by this check.

These are **integrity and provenance-metadata checks, not freshness
checks**. A consistently recorded old set passes. They cannot prove that
the executable was built from its named commit; provenance review and
functional validation are still required when updating a set. Do not
refresh hashes to silence unexpected changes.

`make -C guest prebuilt-check` retains its graphics/Graft-only scope.
Its Makefile and checker are hashed build inputs of both graphics sets;
adding a recipe there requires the corresponding Mac rebuild/records
rather than rewriting their source hashes without a build.

Run the guard's tests directly with
`python3 -I -B guest/tools/radio_prebuilt_test.py` (Python 3.9 or later).

## 2. The whole picture

```
 macOS guest                                    QEMU (vendor/qemu)                Linux host
 ───────────                                    ──────────────────                ──────────
 bluetoothd ── MtkBtGraft (Graft plugin)
   │ HCI over USB (EP0 / interrupt / bulk)
   └──────────────────────────────────────────▶ usb-bt-hci ─── usbfs URBs ──────▶ USB BT adapter
                                                (shows an MT7922 dongle)          (MT7921K, 0e8d:0608)

 airportd / wifip2pd / sharingd
   │ apple80211 ioctls, Skywalk
 AirportMtkWlan.kext
   ├ AirportItlwm controller (en0, WCL)
   ├ MtkAWDLInterface (awdl0)
   └ hal_pv: MtkPvRadio
       │ BAR0 registers, 2 DMA rings of raw 802.11, MSI
       └──────────────────────────────────────▶ reims-wlan-pci (1234:574c)
                                                 ├ reims-wlan-ap: synthetic open BSS "reims"
                                                 │    └ netdev: NAT (slirp) or tap on a host bridge
                                                 └ everything else ─ SEQPACKET ─▶ reims-wifi-radio
                                                                                   ├ monitor vif (RX + injection)
                                                                                   ├ TX anchor AP vif (holds the channel)
                                                                                   ├ identity vifs (firmware ACKs)
                                                                                   └ host phy (MT7921K) ── air
```

Two independent radios on the host carry it: the USB Bluetooth adapter,
given to the guest whole for the VM's run, and the Wi-Fi card, which the
host keeps and shares — the guest gets its own interfaces on the card's
phy, never the host's interface.

## 3. Bluetooth

### 3.1 The path in use: the host adapter through `usb-bt-hci`

`reims-ctl set VM --bluetooth host` (or `host:hciN`) gives the VM the
host's USB Bluetooth adapter while it runs.

- **reims-ctl** (`crates/reims-ctl/src/bluetooth.rs`, `runtime.rs`)
  resolves the adapter by its saved USB port path and vendor:product,
  not by its `hciN` number, which moves after a crash. It opens the
  adapter's usbfs file (`/dev/bus/usb/BBB/DDD`) before QEMU runs, and as
  soon as QMP answers hands it over with `getfd` (`bt0-usb`) and
  `device_add usb-bt-hci,usbfs=bt0-usb`, before the guest's firmware
  runs, so the guest finds the dongle at boot. No root is involved: the
  USB passthrough udev rule `scripts/install-ctl.sh` installs is enough.
- **QEMU's `usb-bt-hci`** (`vendor/qemu/hw/usb/dev-bt-hci.c`, this
  fork's) takes the adapter's interfaces from btusb (`USBDEVFS_DISCONNECT`,
  then claims them), leaving the chip as btusb set it up, firmware
  included. It presents the guest a MediaTek MT7921 under an MT7922
  module's USB IDs (13d3:3568), answers MediaTek's vendor register reads
  and WMT commands with canned values (the guest's firmware loader then
  gives up, which it may: the host already loaded firmware), and relays
  raw HCI — commands from EP0 class requests, events on the interrupt
  endpoint, ACL on bulk, reassembled by their headers. SCO (hands-free
  audio) is not carried.
- **Handback.** QEMU's exit notifier gives the interfaces back to btusb
  (`USBDEVFS_CONNECT`) on a clean exit; reims-ctl's stop does it where
  QEMU could not, and an adapter a killed QEMU left without a driver is
  given back at the next start, `list` or `doctor`. While the VM runs
  the host's own stack has no controller.
- **Why a relay and not `usb-host` passthrough**: under plain
  passthrough macOS's bluetoothd, polling for a controller, flipped the
  MT7921K's SCO interface alternate setting about once a second until the
  chip stopped answering; only a power cut of the host recovered it. The
  relay keeps the guest's USB-level requests away from the chip.
- **The guest side.** bluetoothd does not drive a third-party MediaTek
  controller on its own. Every OpenCore image reims-ctl makes for a VM
  given the adapter carries Graft (`guest/graft`, a kext that routes
  kernel functions for its client plugins, with SIP on), the MtkBtGraft
  plugin (`guest/prebuilt-bluetooth`, built from the guest-driver
  repository's `bluetooth/MtkBtGraft`) that patches bluetoothd's chipset
  checks for MediaTek, and the boot arguments `bt_pcie_srs=1
  bt-transport-override=0`. Without the boot arguments bluetoothd takes
  an internal Broadcom controller's path and stays Off; without the
  plugin it takes another chipset's path and stays Off.

*Measured* on macOS 26.7.1 with an MT7921K (0e8d:0608): bluetoothd takes
the adapter as an external dongle with the host's firmware, state On;
headphones pair and play.

### 3.2 An alternative, built but not wired: an emulated controller and an arbiter

The library also holds a second design, which no launcher uses today:

- `crates/reims-vgpu-wireless/src/bluetooth*`: an emulated HCI
  controller behind an emulated serial port (H4 framing), with the C
  API `rvg_bluetooth_device_*` (`crates/reims-vgpu-c`). Alone it is a
  controller with no radio, answering bring-up with fixed values.
- `crates/reims-vgpu-bt-arbiter`: a host daemon that splits one real
  adapter (its HCI user channel) between the host's BlueZ (through
  `/dev/vhci`) and one guest, serialising commands, owning each
  connection handle, sharing LE scan and advertising sets, and giving
  the guest its own LE static random address.
- Its QEMU device, `reims-bt-uart`, exists at master's QEMU pin, not at
  the radio branches' pin; reims-ctl neither adds it nor starts the
  arbiter.

It would let the host keep Bluetooth while a guest uses it. The path in
use gives the adapter to the guest whole.

## 4. Wi-Fi

### 4.1 The guest driver: AirportMtkWlan with a paravirtual HAL

The guest's Wi-Fi driver is `AirportMtkWlan`, an AirportItlwm-derived
IO80211Family driver for MediaTek MT7921/MT7922, with one addition:
`hal_pv` (`MtkPvRadio`), a hardware layer that drives QEMU's
`reims-wlan-pci` instead of a MediaTek chip. Its source is
github.com/nplourde/AirportMtkWlan; the set reims-ctl bakes into a VM's
OpenCore image is `guest/prebuilt-wlan`, whose `sources.toml` names the
commit.

- At probe, the PCI wrapper tries `MtkPvRadio::match` (1234:574c) before
  the real chips' HAL; the layers above are the same for both.
- The device has no firmware, no crypto engine and no offloads: raw
  802.11 frames go both ways on two DMA rings (256 descriptors of 16
  bytes, 2048-byte slots). Protected infrastructure data is encrypted in
  software (CCMP).
- Above the HAL: the AirportItlwm controller (`en0`, the WCL/Skywalk
  interface airportd drives) and, on macOS 26, `MtkAWDLInterface`
  (`awdl0`, §5).

### 4.2 QEMU's `reims-wlan-pci`

`vendor/qemu/hw/net/reims-wlan-pci.c`, its header
`include/hw/net/reims-wlan-pci.h`, and the wire codec
`include/net/reims-wlan-wire.h`.

- PCI 1234:574c, class 0x0280, one 4 KiB MMIO BAR, one MSI vector.
- Registers: identity (`RWLP`, version 1), radio state and channel, a
  channel request register (the only way the guest moves the radio),
  interrupts (RX, TX, RADIO), the station MAC with its kick, and the
  two rings' base, count, producer and consumer, with a TX doorbell.
- **The identity extension, BAR0 0x40–0x58**: the helper's capabilities
  (bit 0, identities), the AWDL MAC, an enable bit, a kick, and a
  sequence and status the guest polls (0 idle, 1 pending, 2 success, 3
  invalid, 4 failed, 5 unavailable). One AWDL operation is outstanding at
  a time, and the device matches the helper's replies by its own serial.
- Channel requests reach the helper at most every 500 ms, the latest
  winning.
- The device dials the helper's SEQPACKET socket at realize and every
  2 s after a loss, replays the station and AWDL identities after each
  Hello, and keeps device, AP and identity state across migration.

### 4.3 The synthetic access point: where traffic splits

`reims-wlan-ap` lives inside the card. Every frame the guest transmits
passes it first:

- It **keeps** what belongs to its own open BSS `reims` (BSSID: the
  guest's MAC with the locally-administered bit flipped, channel 149 or
  the guest's): probe requests for `reims` or the wildcard, auth,
  association, deauth, and data addressed to its BSSID. Data is turned
  from 802.11 + SNAP into Ethernet for the card's netdev, and the
  netdev's Ethernet comes back as FromDS data into the RX ring. Its
  beacons go into the RX ring every 102.4 ms and never reach the air.
- It **passes on** everything else to the helper, for the real air:
  action frames (AWDL lives in them), probes for other SSIDs, and data
  for other BSSIDs, AWDL's data among them.

The netdev is QEMU's user-mode NAT by default, or with `--wifi-bridge
br0` a tap on a bridge the host already has (through QEMU's
`qemu-bridge-helper`), which puts the guest on the host's LAN with the
router's DHCP. Infrastructure traffic never touches the radio: the
guest's Internet works with the helper stopped.

### 4.4 The host helper: `reims-wifi-radio`

`crates/reims-wifi-radio`, a workspace of its own; one instance per
running VM, started by reims-ctl before QEMU and stopped with the VM. It
runs on `CAP_NET_ADMIN` and `CAP_NET_RAW` as file capabilities
(`scripts/install-ctl.sh` sets them once with sudo), so every privileged
step is netlink it does itself, never a shelled-out `ip` or `iw`.

- **Its own interfaces on the host's phy**, all named `reims…`; the host
  keeps its interface (`wlo1`). For the run the helper takes the host
  interface administratively down (the kernel will not pin a monitor's
  channel while another interface on the phy runs) and restores it as it
  found it on release.
  - a **monitor vif**: the AF_PACKET socket that receives every frame
    and injects the guest's, behind a 16-byte radiotap header (6 Mb/s,
    the channel's frequency). mt76 ignores that rate, so unicast data is
    submitted under 802.1X's protocol number, for which the kernel fixes
    a valid one (§6.4);
  - a **TX anchor**, an AP vif with a beacon of its own (`reimsa`):
    the MT7921 schedules no transmission on a channel no interface of
    the phy holds (*measured*: 14k injected frames, none sent), and the
    anchor holds it. NetworkManager re-types a new AP vif to station
    about 40 ms after its birth (*measured*), so `heal_anchor` restores
    it at creation and every 5 s;
  - **identity vifs**, one per guest identity (§4.5).
- **Channel following.** On the MT7921 a live monitor that changes
  channel goes deaf, so every change recreates the monitor, the anchor
  and the identity vifs on the new channel (`Monitor::recreate`). A
  retune replays the guest's confirmed identities on every attempt —
  move, return and recovery alike — so a failed attempt can never hand
  the next one a half-torn-down live list and a silent identity loss.
  A failed retune whose return verifies keeps the old channel and the
  normal retry; when the return fails too, traffic stays suspended
  while one bounded recovery rebuilds on the requested channel and
  verifies the frame socket, the TX anchor and both identity slots
  before traffic resumes, and a recovery that fails ends the run so
  QEMU sees the radio lost rather than a half-restored radio.
  Requests outside the allow-list — the Wi-Fi Direct social channels
  Canada allows without DFS: 1, 6, 11, 36, 40, 44, 48, 149, 153, 157,
  161 — are ignored. A request must stand 900 ms (`CHANNEL_SETTLE`)
  before the helper acts, at most every 500 ms: a synchronised AWDL guest
  asks for a hop about every 51 ms, and chasing those leaves the radio
  on whichever came last and deaf everywhere else. A request for the
  current channel cancels a pending hop.
- **Filters** (`filter.rs`). Out: no control frames, no beacons, probe
  responses, ATIM, deauth or disassociation (the air is not the guest's
  to kick other networks' stations off), and the transmitter must be one
  of the guest's registered identities. In: none of the host's own
  frames and none of the guest's echoes; unicast only to a guest
  identity; group management always; group data only for AWDL's BSSID
  (`00:25:00:ff:94:73`) or the BSS the guest joined; `--hide-infra`
  withholds real access points' beacons.
- **Diagnostics**: a `stats:` line (rx, tx, dropped, hidden, channel)
  and an `air:` tally of frame classes every 5 s, from a classifier that
  runs before the RX filter, with the first header of each new class.
- **Lifecycle**: one exit for every path, which deletes the identity,
  anchor and monitor vifs and restores the host interface; a signal
  ends it at once, QEMU's absence after 30 s, and a QEMU that never
  dialled after 5 minutes.
- **Host state: NetworkManager's adoption race.** A host NetworkManager
  that manages the phy adopts every fresh `reims…` vif about 20 ms after
  its creation and runs wpa_supplicant on it; while it holds the vif,
  the helper's operations on it answer EBUSY (*measured*
  2026-12-26: with NM managing wlo1, 125 of 130 guest identity requests
  were refused at link_up though every nmcli exclusion answered Ok, and
  the second AWDL slot never filled; with wlo1 unmanaged, 9 of 9
  registered). The code's answer is in the registration: each attempt
  re-asserts the exclusion, waits for NM's device table to show the vif
  released, and retries on a growing, bounded schedule (five attempts,
  ~6.5 s worst case; `register_with_retries`, `wait_nm_release`), and
  the anchor's creation waits the release out too. Whether that
  absorbs the race end to end on an NM-managed phy is pending its
  verification boot; until then the measured-clean state is the one
  below.

  An operator can keep NM off the radio entirely:
  `unmanaged-devices=interface-name:wlo*` in a file under
  `/etc/NetworkManager/conf.d/` (root-owned, e.g. `wlan-unmanaged.conf`)
  and a NetworkManager restart. That is reversible host state, not a
  reims-ctl setting: remove the file and restart NM, and NM manages the
  interface again. What the toggle touches is worth knowing before
  flipping it: with `wlo*` unmanaged the host's own Wi-Fi leaves NM's
  hands, and the card-sharing path (`reims-vgpu-awdl-radio`,
  `crates/reims-vgpu-wireless`'s station module) then refuses with "the
  host's NetworkManager manages no Wi-Fi radio" — the two radio paths
  cannot be served from one host state at once, and the choice between
  them is the operator's. The conf matches `wlo*`, never the `reims…`
  vifs; its effect on the race is indirect (an idle NM on the radio
  lets each per-vif exclusion win), and the kernel-internal collision
  behind the EBUSY hold window is not established.

The socket (`AF_UNIX`, `SOCK_SEQPACKET`, one message per datagram, a
one-byte tag and a little-endian body; `wire.rs`, mirrored by QEMU's
`reims-wlan-wire.h`):

| tag | direction | body |
|---|---|---|
| 0x01 Hello | helper → QEMU | version 1, capabilities (bit 0: identities) |
| 0x02 TxFrames / 0x03 RxFrames | both | count, then length-prefixed 802.11 frames, no radiotap |
| 0x04 SetMac | QEMU → helper | the legacy station MAC, before identities |
| 0x05 SetChannel | QEMU → helper | channel |
| 0x08 Identity / 0x09 IdentityResult | QEMU → helper / back | sequence, kind (0 station, 1 AWDL), enable, MAC / sequence, status |

### 4.5 Identities: why the host's firmware ACKs the guest

Wi-Fi peers retransmit any unicast frame that is not acknowledged within
microseconds, which only the radio's hardware can do; a monitor vif that
merely receives a frame acknowledges nothing (*measured* in the first
spikes: an injected frame to an unknown peer gets no hardware ACK). The
helper therefore registers each of the guest's MACs with the host's
firmware as a managed (station) netdev of its own — never associated,
no supplicant — which is enough for the MT7921 to ACK frames addressed
to it. *Measured*: 5/5 directed frames ACKed to each registered identity,
0/5 to unregistered or removed ones.

There are two slots: 0 is the station identity (infrastructure), 1 the
AWDL identity (`awdl0`'s MAC). The guest asks through BAR0's identity
registers; QEMU sends `Identity`; the helper replaces the slot's vif
(rolling back on failure), swaps its filters to the confirmed addresses,
and answers. The identities are replayed after every channel recreate
and cleared when QEMU disconnects.

## 5. AWDL

AWDL is Apple's peer-to-peer Wi-Fi: devices synchronise on a shared
schedule of availability windows (AWs, 16 TU each), hop between social
channels (6, 44, 149) on a channel sequence they advertise, elect a
master whose clock the others follow, and carry IPv6 between peers on
`awdl0`. Its frames are vendor action frames (category 127, OUI
00:17:f2, type 8) carrying TLVs — periodic synchronisation frames (PSF,
subtype 0) and master indication frames (MIF, subtype 3) — and data
frames under the fixed BSSID `00:25:00:ff:94:73`. The public description
of the protocol is the SEEMOO work and its OWL implementation (§9).

### 5.1 Who does what

macOS 26's own stack (IO80211Family's `IO80211AWDLPeerManager`, driven
by wifip2pd and sharingd) runs AWDL's logic: it decides when sync is on,
keeps the peer table, and builds the frames' content as templates. A
real Apple Wi-Fi chip's firmware does the timing — AW scheduling,
channel hopping, TSF-accurate announcement timestamps. The paravirtual
radio has no firmware, so `MtkAWDLInterface` (`AirportMtkWlan/
MtkAwdlInterface.cpp` in the guest-driver repository) does the
firmware's part in the kext, on a host clock:

- **Arming.** On macOS 26 the controller arms AWDL when its check of
  nine `IO80211AWDLProtocol` vtable slots against the kernel matches,
  advertises the AWDL capability bits, and creates `awdl0` when the
  stack asks for the AWDL virtual interface (Skywalk pools and queues,
  MTU 1484).
- **Configuration** arrives as `apple80211` ioctls (`setAWDL_*`) into
  `MtkAwdlConfiguration`. Sync-enable gates all AWDL TX and RX. The PSF
  template (`setAWDL_SYNC_FRAME_TEMPLATE`) and the MIF template (read
  from the peer manager's own buffer at build-specific offsets) are kept;
  the channel sequence drives the AW events the kext posts. Most other
  settings (election ID and metric, master channel, presence mode) are
  stored and not acted on.
- **Announcements** (`buildAnnouncement`,
  `include/HAL/MtkAwdlAnnouncement.hpp`): a PSF every ~113 ms and a MIF
  every ~225 ms, each built from the OS template with every TLV copied
  unchanged — services and AirDrop records, hostname, HT/VHT
  capabilities, version — except the timing and election TLVs, which
  the kext writes itself: sync parameters (4, from a followed peer's
  clock when one is fresh, else a local epoch), a channel sequence (18,
  sixteen slots of the active channel), election v2 (24, following the
  peer's master or a constant metric of 60) and the sync tree (20).
  Election v1 (5) is dropped and not rebuilt.
- **Timing.** The kext learns peers from their action frames
  (`observeAction`: up to 8 peers, their sync TLVs and elections), binds
  a timing peer, tracks its extended-AW clock (`PeerSchedule`), and
  classifies the window state (no schedule, stale, collecting samples,
  low agreement, waiting, eligible). It posts AW start and end events to
  the stack on a 65.536 ms grid of the host clock, only while sync is
  on, a channel is active and the identity is registered. Received
  action frames go to the stack's management input; frames that arrive
  while sync is off are refused (`RxWhileSyncOff`).
- **The channel.** `getAwdlChannel` answers 149 when the guest is not
  associated (the real chips' HAL answers 6) and the BSS channel when it
  is; announcements wait (`NotReady`) while the radio is elsewhere and
  ask for the channel through `CHANNEL_REQ`. The helper follows only
  settled requests (§4.4), so in practice the guest's AWDL lives on one
  channel.
- **The identity follows the channel** (`syncHardwareMac`): `awdl0`'s
  MAC is registered with the host (§4.5) while a channel is active and
  cleared only when it is lost, not on every sync-off cycle; the radio's
  `setAwdlMacAddress` is submit-once, poll-on-next-call, and a disable
  that has not been confirmed clears the kext's bookkeeping so the next
  enable resubmits. (Kext `0dd5a4e`; before it the identity flapped with
  idle sync cycles and the host dropped the guest's frames while it was
  cleared — radio.md, "Dec 20, late night".)

### 5.2 The data plane

`awdl0` carries link-local IPv6. The kext takes the stack's Ethernet
packets from Skywalk, frames them as AWDL data (an AWDL LLC header,
checksums recomputed), and sends them through the same TX path; it
can pause data using reliable peer timing, but `serviceData` enables
that pause and its departure budget only with firmware completion
reports. PV has no such reports, so it uses probe pacing instead:
a 2 ms interval, with an early refill allowed after fresh peer RX.
This is not a peer-window gate. It
parses received AWDL data back into Ethernet for Skywalk, answers a
peer's Block Ack requests itself (responder only), counts the ACKs the
helper passes back as the radio's only TX status (the radio reports no
completions), and programs `fe80::%awdl0/64` and a permanent NDP entry
for each peer over a routing socket.

### 5.3 The path to the air, end to end

Guest → air: the stack's template or packet → `MtkAWDLInterface` builds
the 802.11 frame → `MtkPvRadio::transmitAwdlAnnouncement` (identity
registered, radio on the expected channel) → TX ring → QEMU, whose AP
passes it on → `TxFrames` → the helper's TX filter → radiotap →
monitor vif → the air, on the channel the anchor holds.

Air → guest: the monitor vif → the helper's classifier and RX filter →
`RxFrames` → QEMU's RX ring and MSI → `MtkPvRadio`'s RX drain: ACKs to
the AWDL identity as TX status, AWDL data to `awdl0`, Block Ack to the
responder, AWDL action frames to `MtkAWDLInterface` and the stack.

## 6. AirDrop

AirDrop is sharingd's, in the guest, unchanged. It stands on the two
radios above:

### 6.1 The Bluetooth trigger

A receiver does not advertise AirDrop all the time. A sender with the
share sheet open broadcasts an AirDrop Bluetooth LE advertisement; a
receiver in Everyone mode (or one whose contacts match) that hears it
starts its AirDrop Bonjour server on `awdl0` and stops it when the
advertisement goes away. *Measured* in the guest: "Found BLE device",
"Device in everyone mode", "Starting AirDrop Bonjour Server" — 3½
minutes after boot the first time, and again on each opening of the
phone's picker. This is why the guest appears on the phone only some
time after each boot: its Bluetooth must be up and must hear the phone.
The 3½ minutes is before the §6.4 advertising-gate shim. *Measured*
2026-12-24 on a fresh boot with it (round `restart-20261224-071502`):
the guest's `awdl0` came up as the owner opened the picker, the phone
joined as an AWDL peer 5 s later, the guest advertised its AirDrop
endpoint 32 s after that, and the owner timed the VM appearing in the
picker at about 30 s after opening it.

### 6.2 Listing

Both directions list over Bluetooth: macOS 26 and iOS discover nearby
AirDrop receivers as application services whose names arrive over
Bluetooth. *Measured*: the iPhone listed the guest about 45 s after the
guest's server started, and the guest's AirDrop window listed iPhones,
both while `awdl0` had received no unicast.

### 6.3 Connection and transfer

The completed macOS 26 transfers use QUIC/TLS over UDP on `awdl0`
(*measured*): sharingd exchanges HELLO, ASK and UPLOAD messages over
link-local IPv6 carried in AWDL data frames. The receiver validates the
sender and receives the file; whether an acceptance prompt is needed
depends on the sharing policy. Both devices also advertise
`_airdrop._tcp` (the guest's port 8770), but that TCP listener was not
the data channel of these transfers. Capturing only TCP misses them.

### 6.4 Validated transfers and the fixes

AirDrop works both ways, with receipt confirmed on the VM and the
iPhone. The final from-scratch retest is closed as of 2026-12-24; no
additional retest is pending. The tested revisions, operational
checkpoint and remaining portability work are in
[project-log.md](project-log.md).

The first phone-to-VM success was on 2026-12-23, round
`restart-20261223-114810`, helper `c03439ad6` and kext `e632c22`.
`IMG_3399.HEIC`, 2,031,557 bytes, arrived and decoded at 5712×4284;
its recorded SHA-256 is `dc2d8ede…00b4`. UPLOAD processing began at
12:05:01 and receive completion was logged at 12:13:46. The fixes below
removed the slow receive path and advertising-startup failure. The
investigation remains in this file's history and in the rounds'
provenance records, outside the repository.

**The fault: unicast data had no rate 5 GHz can send.** The guest's
SYN-ACKs, and its own connects, never reached the air on channel 149.
- *Read from code* (Linux v7.3.9; Fedora's patches were not compared):
  mt76 fixes the rate of management and group-addressed frames to the
  band's lowest and leaves a unicast data frame's to the firmware
  (`mt76_connac2_mac_write_txwi_80211`). The rate in the injected
  radiotap header is not used, since the driver has its own rate control.
- *Measured* on channel 6: injected unicast data goes out at 1 Mb/s, a
  rate that 5 GHz does not have.
- The helper now submits unicast data under 802.1X's protocol number, for
  which mac80211 asks for the lowest valid rate
  (`IEEE80211_TX_CTL_USE_MINRATE`) and the driver fixes it. The frame's
  bytes are unchanged (`tx_protocol`, `radio.rs`).

*Measured* on channel 149 with a MacBook as an independent receiver, 20
frames of each class from each helper, no VM (round
`ch149bench-20261223-065609`):

| helper | multicast data heard | unicast data heard |
|---|---|---|
| `adfd0ef67`, before | 20 of 20 | 0 of 20 |
| `c03439ad6`, after | 19 of 20 | 20 of 20, at 6 Mb/s |

That the firmware picks 1 Mb/s on channel 149 as well is an inference:
a frame that is not sent shows no rate.

**6 Mb/s is a ceiling, not a setting.** *Read from code* (Linux v7.3.9):
for the frames it fixes, the MT7921's driver takes the rate from one
input, the sending interface's `basic_rates`
(`mt76_connac2_mac_tx_rate_val`, connac2: `ffs(conf->basic_rates) - 1`).
mac80211 sets that set at association and AP start and never for a
monitor vif, so the empty set falls back to `mt76_rates` index 0, offset
4 on 5 GHz (`mac80211.c`'s table: CCK 1–11, then OFDM 6–54): the band's
lowest legacy rate — OFDM 6 Mb/s at 5 GHz, which is the pin the sniffer
measured, and CCK 1 Mb/s at 2.4 GHz (*predicted*; AWDL data runs only at
5 GHz). Nothing else reaches that choice: the radiotap rate byte does
reach `info->control.rates[0]` (mac80211 parses it and skips rate
control, `ieee80211_parse_tx_radiotap`) but connac2's `write_txwi` never
reads it, and the bitrate mask and `mcast_rate` have no nl80211 API on a
monitor vif. The injection interface therefore carries no data frame at
any rate other than the band's lowest on an MT7921: 6 Mb/s is what a
VM→phone transfer gets, and only a host driver change or another
adapter raises it. The helper keeps the PAE submission — it is the rate
that works — and `tx_radiotap`'s rate byte is decoration.

The last failed send, round `restart-20261222-230611` with helper
`adfd0ef67`, matches (*measured*): inside the MacBook's two windows the
guest submitted 372 unicast data frames and none was heard, against 5528
of 5606 broadcast actions and 51 of 53 multicast data frames.

**Why it was slow: the phone's A-MSDUs were dropped.** *Measured* in the
completed round (12:05:01–12:07:10): of 632 phone frames over 2048 B —
A-MSDUs of two 1293 B subframes — the guest answered 1; of 611 frames of
1000–2048 B, 600. The helper's `wire.rs` `MAX_FRAME` is 2352 and dropped
the larger frames uncounted; the device's limit is 2352 and the kext's
slot 2048.

*Fixed 2026-12-23, helper only* (`crates/reims-wifi-radio/src/amsdu.rs`):
the helper's receive path splits AWDL A-MSDUs into ordinary QoS Data
frames — validating the whole aggregate first, keeping each subframe's
addresses, LLC and IPv6 bytes, and clearing the A-MSDU-present bit —
so the 2352 and 2048 limits never see an aggregate. The kext and QEMU
limits are unchanged. *Measured* in round `restart-20261223-224359`:
6,652 subframes split at the recorded sample, 0 rejects, 0 wire-size
drops. A phone→VM photo (reported file size 2,451,150 B, de-duplicated
in Photos; the guest's measured awdl0 counter increase was
2,685,755 B) ran `UPLOAD request`
23:13:41.130 → `decompression succeeded` 23:13:42.838 = **1.71 s** of
bulk. The owner confirmed receipt. The earlier smaller file took nearly
nine minutes from UPLOAD to completion; different files and timing
boundaries must not be treated as a controlled speedup ratio. A VM→phone
send the same boot (awdl0 `Obytes` +7,590,444 B) ran `Sending UPLOAD`
23:14:26.970 →
`Finished sending UPLOAD` 23:14:46.333 = 19.4 s (~3.1 Mb/s by interface
bytes, including overhead, not measured RF airtime),
the guest got the phone's `UPLOAD response` at 23:14:46.537, and the
owner confirmed the iPhone received it — the first VM→phone send with
confirmed receipt. The split survives a fresh boot: round
`restart-20261224-071502` split 148 subframes, 0 rejects, 0 wire-size
drops.

**Final from-scratch retest** (*measured*, 2026-12-24, round
`restart-20261224-093945`): from the reboot command, the endpoint was
advertised at +33 s, awdl0 was up at +56 s with the phone already peered,
and the first upload began at +71 s. The owner reported immediate
listing in the picker; the small item completed in about 1.1 s, with a
49 ms wire interval. This was not a megabyte-scale photo and supplies
no replacement for the bulk figures above. The helper continued
splitting A-MSDUs with zero rejects and zero RX drops. The owner closed
the retest; the VM and helper were subsequently stopped.

**The fixed discovery delay: the MT7921's LE advertising gate.** *Measured*
in `restart-20261223-114810`'s `usbmon-long.pcap` and HCI trace: LE Set Extended
Advertising Enable (`0x2039`) for the set with a random own address is
answered `0x12` at about 66 cycles a second until the guest's own LE Set
Advertising Set Random Address (`0x2035`) succeeds in the address
rotation at 12:03:08, after which the enable succeeds and the phone's
first AirDrop HELLO follows at 12:03:17. The firmware answers `0x42` to
`0x2035` while the set's parameters (`0x2036`) are not yet created, and
macOS's driver always sends the address first — so the set's address only
lands when a rotation happens to follow a set the firmware already knows.
A QEMU shim replays the guest's own address just before an enable that
still misses it, per set, swallowing the replay's completion
(`hw/usb/mtk-adv.c`, unit-tested). The shim and its follow-up fixes
are integrated into the local QEMU `guest-radio` branch at `74f13705fb`;
main repository commit `6d9f3b233` records that gitlink. Shown on a boot
(*measured*, round `restart-20261223-163455`):
its two replays complete `0x00`, the guest's advertising cycles complete
with `status=0` and its daemon stays in `Advertising`, and its `0x2039`
peaks at 12 a minute against the ~66 Hz of the rounds whose shim misread
the wire. Shown on a fresh boot with the shim in `vendor/qemu` (*measured*,
round `restart-20261224-071502`): its two replays complete `0x00`, 108
`0x2039` commands go through the whole boot, and the guest is listed on
the phone about 30 s after the picker opens — §6.1, against the 3½
minutes before the shim. These are measurements of this local build,
not a claim that an upstream release or every installed binary carries it.

**What works** (*measured* in the earlier independent capture, round
`restart-20261222-230611`, unless named):
- The phone and the guest hear each other's AWDL announcements, and the
  phone's schedule is tracked.
- The phone's unicast reaches the guest, and the guest's registered
  identity ACKs it: 105 of 106 frames were followed by an ACK to the
  phone.
- macOS answers the phone's SYNs in about 2 ms, with valid checksums
  (round `round-guestcapture-20261221-172502`).

**What the TCP connections are.** The guest's port 49152 is `rapportd`'s
Companion Link listener (Dec 20 guest log), and 59543 was the phone's.
Later `lsof` output on 2026-12-23 also names `rapportd` as owner of that
boot's extra listeners, 64782/64783; the exact owners of earlier
per-boot ports (53317, 55333, 57056, 64382) were not captured. Companion
Link connects without a send, so a connection does not identify an
AirDrop sender. No capture through Dec 21 holds a connection to the
advertised AirDrop TCP port 8770; that says nothing about QUIC/UDP
transfers.

**What the monitor's records mean**:
- An 11-byte-radiotap copy of a submission is mac80211's status echo. Its
  `TX_FAIL` is mt76's 250 ms status timeout and appears for every injected
  unicast, sent or not.
- A frame on the helper's own monitor was handed to the driver; only
  another receiver shows it was sent.
- The monitor does capture peers' ACKs: on channel 6 it captured the same
  40 as the MacBook. An ACK names its receiver only, never its sender.
- An access point ACKs an unassociated station's probes but did not ACK
  its data (an ESP32-C6, channel 6), so it is no test of data ACKs.

**Not the cause of the original total unicast loss**: the guest's
schedule timing. A replay of the kext's own `PeerSchedule` would have
held 9 of 102 failed submissions (round `restart-20261221-202402`).
This does not establish that timing can never affect a later run.

*Read from code*, and still so: PV reports no completions, so the data
pump's schedule pause and departure budget are off
(`completionReports=false`) and unicast is paced by the probe alone.
Announcements are timed to the peer's window; data is not. With frames on
the air this may start to matter: one sent outside the peer's windows is
retried about 15 times and then lost.

**Next**: no functional AirDrop retest is pending. A faster valid
VM-transmit rate is performance work: unicast data now goes at the
band's lowest rate, so bulk stays modest. Other hardware and other
Continuity features remain unvalidated; the passing runs do not remove
the limits in §8.

## 7. Observing it

- **Guest**: `ioreg -r -c MtkAWDLInterface -w0` publishes the AWDL
  interface's state as `MtkAwdl*` properties — configuration calls and
  templates (`MtkAwdlTemplateTlv7`…), channel and identity
  (`MtkAwdlActiveChannel`, `MtkAwdlDevActive`), peers and window state
  (`MtkAwdlWindowState`, `MtkAwdlFollowingMaster`), announcement and
  data counters (`MtkAwdlMiSent`, `MtkAwdlRxDataUnicast`). They publish
  in batches (every 512 frames for some): unchanged properties need not
  mean unchanged counters. RX seen/unicast/multicast counts precede the
  link/channel gate and do not prove delivery. `MtkAwdlCallback*`
  records return-code changes, not every invocation. The kext's `IOLog`
  lines do not reach the unified log. sharingd's AirDrop decisions are in
  `log show --predicate 'process == "sharingd"'` (categories
  `AirDropNW*`).
- **Host**: the helper's log (`stats:`, `air:`, identity requests and
  their results). For the air itself, `tcpdump` on the helper's monitor
  vif, with `-s 0` (the guest's MIFs run to about 1 KB; a short snap
  length hides their last TLVs) and `-Z` the user so the capture can be
  written in the user's directories; read AWDL TLVs from the raw bytes,
  recording the kext revision and capture window with each result.
  Older captures have a malformed HT TLV that stops Wireshark's AWDL
  decoder; the lengths above apply to the corrected kext.
  The host's own transmissions are seen there as they are injected,
  which is not proof they left the antenna: an independent receiver (the
  ESP32-C6 air tap of the experiments, or a MacBook in monitor mode —
  `forensics/mac-sniffer/mac-capture.sh CHANNEL SECONDS OUTDIR` runs a
  remote radiotap capture with TSFT and FCS, 20 MHz only, bad FCS in
  radiotap flag 0x40) or a peer's ACKs are.

## 8. Known limits

The proposed feature gates and their acceptance criteria are in
[project-log.md](project-log.md#radio-roadmap--2026-12-24): land the local
runtime-directory fix, validate Handoff, then qualify Mirroring before
attempting a session. The roadmap is not authorization for new VM/phone
rounds or a claim those features work.

- The paravirtual radio reports no TX completions, no RX rate, a fixed
  RSSI and 20 MHz width; the guest's AWDL stays on one channel.
- AW timing runs on the host's clock, not a TSF; announcement timestamps
  are host microseconds.
- The MIF template is read at offsets specific to macOS 26 build 25G342,
  and arming checks the AWDL protocol's vtable: other builds may need
  both updated.
- Infrastructure Wi-Fi joins only the synthetic open BSS; WPA2/WPA3 over
  the air is not carried, by decision.
- One helper and one guest per VM; the guest gets the host's Bluetooth
  adapter whole.
- Docs to bring in line with the code: qemu.md names the monitor vif
  `reims<vm>mon` (the code names it `reims` + a slug + a hash) and
  describes channel coalescing from before the 900 ms settle.

## 9. References

- **OWL — Open Wireless Link**, github.com/seemoo-lab/owl: an open AWDL
  implementation in C for Linux and macOS, in user space, by TU
  Darmstadt's SEEMOO lab; archived (read-only) since October 2026. Its
  `src/frame.h` defines every AWDL TLV; `election.c`, `sync.c`,
  `channel.c`, `tx.c` and `peers.c` are the reference for election,
  availability windows, channel sequences, frame construction and what
  makes a peer usable. The guest kext's election parser and local
  schedule follow it (`MtkAwdlAnnouncement.hpp`, `AWDLLocalSchedule.hpp`).
  Two of its design notes meet ours: it needs a card in *active* monitor
  mode, one that ACKs the frames it receives, which the identity vifs
  give (§4.5); and it takes over the whole Wi-Fi interface, suggesting a
  separate monitor interface as the way to keep an AP connection, which
  the helper does. OWL is GPL-3.0: it is a protocol reference here, and
  its code is not copied into the GPL-2.0 kext.
- **OpenDrop**, github.com/seemoo-lab/opendrop: AirDrop's protocol over
  OWL, the reference for the AirDrop exchange above AWDL.
- Milan Stute, David Kreitschmann, Matthias Hollick, "One Billion
  Apples' Secret Sauce: Recipe for the Apple Wireless Direct Link Ad hoc
  Protocol", MobiCom 2018 (doi:10.1145/3241539.3241566).
- Milan Stute et al., "A Billion Open Interfaces for Eve and Mallory:
  MitM, DoS, and Tracking Attacks on iOS and macOS Through Apple Wireless
  Direct Link", USENIX Security 2019.
- Wireshark's AWDL dissector, `epan/dissectors/packet-awdl.c`, the
  second reference the kext's parsers follow.
- AirportItlwm / ForbiddenItlwm: the IO80211Family driver lineage the
  guest kext derives from, the source of its macOS 26 AWDL interface
  registration.
- Graft (`guest/graft`): the kernel plugin host MtkBtGraft runs in.
