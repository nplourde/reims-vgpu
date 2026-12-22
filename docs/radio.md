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

## 1. Where things stand

| feature | path | state |
|---|---|---|
| Bluetooth | host USB adapter relayed by QEMU's `usb-bt-hci` | working: pairing and audio (*measured*) |
| Wi-Fi, infrastructure | `reims-wlan-pci` and its synthetic AP, NAT or host bridge | working: join, DHCP, IPv6, zero-loss traffic (*measured*) |
| Wi-Fi, real networks | through the real radio | listed; open networks only, WPA2/WPA3 deliberately not carried |
| Universal Clipboard | Bluetooth companion link | working both ways with an iPhone (*measured*) |
| AWDL | guest kext → `reims-wlan-pci` → `reims-wifi-radio` → the host's radio | on the air, synchronised with a real peer on channel 149 (*measured*) |
| AirDrop discovery | Bluetooth trigger, AWDL advertisement | the guest is listed on the iPhone, and the guest lists iPhones (*measured*) |
| AirDrop transfer | TCP/IPv6 over AWDL | not working: the phone hardware-ACKs none of the guest's AWDL data — the PV data plane sends at an arbitrary phase against the peer's AW schedule, where bare-metal firmware windows TX into it (*measured*, §6.4) |
| iPhone Mirroring, other Continuity | AWDL | not started; they stand on the AWDL data path |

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
    the channel's frequency);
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
pauses data when the followed peer's schedule says the peer is away —
that pause is the bulk-flow path, and what paces a trickle instead is
the bounded probe, one unicast per 2 ms at any phase. The bare-metal
firmware's own windowing of transmit (the WTBL radiates peer unicast
only inside the peer's AW on its scheduled channel) has no PV
counterpart; §6.4's Dec 21 diagnosis is exactly that gap. It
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

### 6.2 Listing

Both directions list over Bluetooth: macOS 26 and iOS discover nearby
AirDrop receivers as application services whose names arrive over
Bluetooth. *Measured*: the iPhone listed the guest about 45 s after the
guest's server started, and the guest's AirDrop window listed iPhones,
both while `awdl0` had received no unicast.

### 6.3 Connection and transfer

To send, the sender resolves the receiver's `_airdrop._tcp` service on
`awdl0` and opens TLS over TCP to it (port 8770 in the guest's listener)
— link-local IPv6 over AWDL data frames. The receiver shows its
acceptance prompt when the sender's request arrives.

### 6.4 Where it stops today

*Measured*, Dec 21, round `restart-20261221-115900`, guest kext
`768fcad`: the rebuilt election-v1 and HT-capabilities announcements
(TLV 5, length 21; TLV 7, length 9) are present in the capture. The phone
sends TCP SYNs to the guest, which answers in about 2 ms; the handshake
does not complete, and the owner's send times out. This supersedes the
earlier observation of broadcast-only traffic, not a working transfer.

The guest's unicast data appears repeatedly with the same 802.11 sequence
number, about 60–100 ms apart, and the guest reports no radio-heard ACKs.
This supports a guest-to-phone delivery problem, but the local monitor
and missing ACK observations do not establish whether the phone heard
the frames or transmitted an ACK. Read from OWL's `src/tx.c`,
`ieee80211_init_awdl_data_hdr` also sends plain non-QoS data with zero
duration; those differences from the phone's frames alone do not
establish malformed guest TX or rule out a device-specific issue.

The three recorded link downs have unresolved timing. The kext's
`record()` timestamps return-code changes, not every callback, so its
last recorded sync-setting callback cannot date the last sync toggle.
Current enabled state and batched RX counters cannot exclude intervening
downs. Gate 2 (schedule/announcement agreement and delivery) remains
open.

*Measured*, later Dec 21, kext `ea70a79`, guest capture starting
17:39:25: peer SYNs reach the macOS `awdl0` capture and macOS generates
SYN-ACKs. All 84 outgoing TCP packets match the complete IPv6/TCP bytes
in the host's monitor records, with valid TCP checksums, and no completing
TCP ACK is captured. Timestamped link history and fresh counter samples
show the link stays up through the reported failure, without new
link-down TX losses, wrong-channel RX drops or Skywalk drops.

Radiotap review identifies that round's repeated monitor records as
submission plus TX-status echo, **not two observed air transmissions**:
84 submissions and 84 status records with `TX_FAIL=0x0001` and zero
reported retries. The flag records the lack of a driver ACK indication;
untracked or timed-out hardware status can also leave that indication
absent. The local capture therefore establishes submission integrity,
not RF transmission or phone reception. Review the radiotap headers
before interpreting earlier rounds' similar repeats as retransmissions.

The same round contains two incoming A-MSDUs (five SYNs total) that
do not reach `awdl0`; the native decoder explicitly rejects aggregates,
and its rejection counter rises by two. Guest-driver candidate `8055473`
adds an OWL-style subframe walk using the existing LLC/AWDL decoder and
net80211-style whole-aggregate validation. Its full macOS suite and
Tahoe kext build pass; it is not yet deployed. This fixes a demonstrated
receive gap, not an established explanation of the nonaggregated
handshake failure. Gate 2 remains open.

*Measured*, later Dec 21 again, kext `e632c22` (the QoS/pacing fix and
pump diagnostics), round `restart-20261221-202402`, capture
`monitor-gate2-225027.pcap`: gate 2's framing check passes — all 204
guest→phone data frames are QoS TID 0 with the A-MSDU bit clear — and
the transfer still fails. The phone is not action-silent (an earlier
zero misread action frames' addr3, the AWDL BSSID, as the transmitter —
lessons.md): it sent 1628 AWDL action frames against the guest's 1579,
both near 11/s with Apple-OUI sync TLVs. Cluster timing is healthy;
only the data plane fails. The phone hardware-ACKed **none** of the 204
guest unicast data frames, and the kext's own
`MtkAwdlRadioTxStatusAcks` agrees. The phone's schedule is the idle
class: AW 16 TU, 3–8 of the 16 extended-AW entries on channel 149 plus
one ch 6 slot, through nine sequence generations in 142 s. The guest's
data left in nine bursts, and the three largest (78, 80 and 52 frames,
88% of all its data) each began while the phone's own TLV-18 sequence
scheduled it off channel 149.

That is the diagnosis, read with `serviceData`'s code. On bare metal
the MT7921 firmware owns AWDL's windowing of transmit — the peer
schedule goes into the WTBL, unicast radiates only inside the peer's AW
on its scheduled channel, the firmware hardware-ACKs and reports
per-frame TX status — and everything in the pump that reads firmware
answers exists to cooperate with it. Over the PV HAL those answers are
constants: `readAwdlAnnouncementCompletions` never sets `dataInFlight`
(the in-flight bound never binds), `peerBaState` is only Idle/Disabled
(the BA and aggregation paths never open), the away-window gate is
behind `completionReports`, and the presence fallback wants a phone
data ACK within the last 20 ms — which never comes. What then paces
unicast is the bounded probe alone: one frame per 2 ms at an arbitrary
phase against the peer's AW grid. A phone that listens on 149 for only
3–8 of every 16 AWs is asked to catch frames it is scheduled never to
hear, so it ACKs none and the session starves while both stacks retry.
The base driver's AirDrop support is proven on real MT7921/MT7922 cards
(its README), so the gap is this PV adaptation, not the AWDL core.

The fix candidate takes the firmware's window into the kext's PV path:
gate non-group unicast on the followed peer's predicted presence on the
active channel from its schedule entries — with the idle peer's AW-start
inlet the driver already documents (such a peer is reliably awake only
at the first `awWindowUS` of each AW) — retime the data pump to wake
inside the next predicted window, and publish a held-frames counter. It
lands with a suite case (a peer schedule that says away defers the
unicast); then one owner-initiated phone send, whose gate is a nonzero
phone ACK count and a completed handshake.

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
  ESP32-C6 air tap of the experiments) or a peer's ACKs are.

## 8. Known limits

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
  describes channel coalescing from before the 900 ms settle; the
  helper's README still calls it a scaffold.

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
