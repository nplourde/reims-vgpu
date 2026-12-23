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
| AirDrop transfer | TCP/IPv6 over AWDL | not working: the sessions the peer holds are Continuity Companion Link, those handshakes stall in both directions, and no capture ever connects to the AirDrop port the guest advertises (8770); the peer's frames reach the guest and macOS answers, but no captured ACK addresses the guest, and the echo of every guest unicast carries `TX_FAIL` — which this host's driver emits for every injected unicast, so it says nothing about the air, and a channel-6 bench rerun beside an independent MacBook monitor shows the host path injects every frame class and the host monitor captures exactly the ACKs the sniffer captures (40 of 40), the bench's AP simply not ACKing an unassociated sender's data at all (*measured*, §6.4), so the guest's missing data ACKs on channel 149 are unlikely instrument blindness; the cause is not established |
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

The last measured send is round `restart-20261221-202402` (the gate-2
round): guest kext `e632c22`, helper `adfd0ef67`, monitor capture
`monitor-gate2-225027.pcap` on channel 149, an owner-initiated send that
failed. Numbers below are from that capture unless another round is
named; the scripts that reproduce them are kept with the round's
evidence, outside the repository.

**`ca:a4:de:30:a2:4b` holds every Continuity session with the guest;
which iPhone made the sends is not established.** *Measured*: over the
Dec 20–21 rounds the pinned channel held at
least three AWDL iPhone addresses — `ca:a4:de:30:a2:4b`,
`da:ec:c1:0e:7a:7f` and `06:0a:fe:65:38:a4` — with `da:ec` and `ca:a4`
coexisting in smoke run 2 (`restart-20261221-065732`: 423 and 426 tx
frames), and the owner says two of their iPhones were nearby during the
Dec 21 sends. The earlier naming — `da:ec` as "the owner's phone" (the
smoke scripts' label) and `ca:a4` as an unrelated bystander — is
withdrawn below: nothing in the evidence supports either label, and
`da:ec` never holds a session with the guest.

What the captures do fix is behaviour, and it names one MAC across the
surviving rounds. `ca:a4:de:30:a2:4b` is elected AWDL top master in
`restart-20261221-081107`; its AWDL SERVICE_RESPONSE TXT records decode
to "Nicolas Plourde's iPhone" (`_applicatingservicepairing`,
`_appsvcprepair`, `_companion-link`); the guest's rapportd ties its
link-local `fe80::c8a4:deff:fe30:a24b` to CLink UUID
`f2f2e83f-726a-4059-94e4-af3bee319122`; and in the owner-initiated
failed send of 17:39–17:40
(`round-guestcapture-20261221-172502`) its SYN opens a TCP to the
guest's 49152, which answers in about 2 ms, while the guest's three
connections to its port 59543, 72 SYN air frames, are its own
Companion Link attempts to the phone's rapportd port. Two iPhones are
on air in that send window — `ca:a4` transmits 1185 frames,
`06:0a:fe:65:38:a4` 426, `da:ec` zero — and only `ca:a4` holds TCP
with the guest.

Those TCP sessions are Continuity Companion Link, not AirDrop, by
their ports' owners (below), and that withdraws two claims made here
on 2026-12-21. “The peer is whoever opens the session TCP during the
owner's send” is withdrawn: a peer holds Companion Link without any
send — the guest's SYNs to 59543 are in every capture, the pre-send
air capture of 224617 (`air-2305.pcap`) among them — so the address
holding TCP with the guest is its Continuity peer, not shown to be the
iPhone that made the sends. Identity is not behavioural after all: an
AWDL address rotates between rounds, a restored iPhone carries the same
device name, and no guest log ties a sharingd device record to an AWDL
address. “No second iPhone AirDropped with the guest” is withdrawn
too, replaced below by the narrower measured statement.

A TCP census of every surviving capture says the same address holds
every phone side connection in every session of Dec 21 (*measured*,
2026-12-22, recounted frame by frame over the monitor captures — the
first census's tshark counts missed frames and are superseded; the
scripts are `forensics/tcp_syn_census.py` and
`forensics/tcp_retest115900.py` with the evidence). `ca:a4` is the only
opener of TCP to a guest receive port in each of the 145100, 171320,
172502, 1849 (`round-transfer-8055473-1849`, guest
`f6:55:13:51:b7:c1` of the aggregate build `8055473` boot) and gate-2
captures: 50, 13, 13, 65 and 37 air frames to the guest's 49152, SYN
retransmissions included, holding 4, 1, 1, 5 and 3 distinct connections,
and no other address opens one in any capture. In 1849 its six
connections to 49152, some 40 s apart, all stall in the handshake.
115900 was first read as holding no TCP because only
`mon-115900.pcap`, 4000 frames with one AWDL IPv6 frame, was checked;
the round's send window is in `mon-retest-115900.pcap`, filed beside
the other round rather than in the round's directory, and it holds two
`ca:a4` connections to that boot's ephemeral listener 53317 and one to
49152 whose SYNs predate the capture.

**The port the guest advertises for AirDrop is never used** (*measured*,
145100 and 172502): the guest's mDNS announces `_airdrop._tcp` SRV on
port 8770, targeting the UUID domain
`19b1ddad-1ebb-4b11-86fd-77ed22b24de8.local`, stable across boots while
the instance hash changes; no capture holds a connection to 8770, so no
captured send ever dials the port either device announces for AirDrop —
in the phone's own capture its `sharingd` announces 8770 and its log
shows it listening there. The listener the phone does reach is the
guest's `rapportd`: its log registers `_companion-link._tcp` on awdl0
at port 49152 and starts its “AirDrop listener (legacy mode)” on the
same port (*measured*, Dec 20 guest `log show`; the `CLink-<hash>`
instance name changes per boot, the UUID hostname and port do not), and
the guest's tcp tap answers the phone's SYNs from 49152 in ~2 ms. Which
guest process announces the 8770 SRV, and which of the phone's
subsystems dials 49152, the kept logs do not say. Near an attempt
`ca:a4` opens a second TCP to a per-boot ephemeral guest listener:
64382 in 145100, 171320 and 172502 — one boot, guest
`aa:06:e7:7c:67:06` — 53317 in 115900, 57056 in 1849, 55333 in gate-2.
Both listeners
are the guest's and both answer: in the 172502 guest-side tap the guest
SYN-ACKs the phone's SYN to 64382 within 2.5 ms of receiving it. Which
process owns those ephemeral listeners the captures do not say.

**The stall, at the 802.11 layer** (*measured*, 1849): each side repeats
its handshake segments as fresh 802.11 sequence numbers — one of the
phone's SYNs goes out 13 times over 20 s (8–11 distinct sequence
numbers), one of the guest's SYN-ACKs some 50 times over 45 s (~24
distinct numbers) — no TCP ACK of any kind appears on the wire, and the
guest's TCP ends each connection with a RST, while the monitor on the
same channel sees every send of both sides. The phone retries at the
app layer: six connections to 49152 over five minutes, and a burst of
six simultaneous connections to its second port at 18:48:51. What each
side does receive from the other, and why no ACK is ever seen, the
captures do not settle. The stalled flow is Companion Link, so the
failure is not AirDrop's alone, and it runs both ways (*measured*, all
captures): the guest opens one to six connections to the phone's CLink
port 59543 — six in 145100, one in 171320, three in 172502, two in
115900, three in 1849, two in gate-2, one in each 224617 file — each
retransmitting its SYN 20 to 26 times on air, and no capture holds a
SYN-ACK from the phone on any of them; where the phone dials a guest
listener instead, the guest answers and ends the connection with a RST
once the retries exhaust. AirDrop's own channel never stalls because it
is never opened: no capture carries a connection on 8770. `da:ec` holds
zero frames in every Dec 21 capture and appears paging only on Dec 20;
`06:0a` is present in the 145100 tail, 171320 and 172502, and besides
AWDL action frames sends only IPv6 multicast (mDNS, MLD). Neither
exchanges unicast data with a guest in these captures; what a second
iPhone did, inside an AirDrop UI or otherwise, outside what these
captures hold, the captures cannot see.

**What works** (*measured*):
- Discovery and synchronisation with the Continuity peer: 1628 AWDL
  action frames from it and 1579 from the guest, counted by addr2. Its
  schedule has 16 TU AWs, 3–8 of its 16 entries explicitly on channel
  149, a channel-6 entry, and the rest unspecified.
- The peer opens Companion Link TCP to the guest's 49152, and macOS
  answers. In the Dec 21
  guest-capture round (kext `ea70a79`) its SYNs reached `awdl0`, macOS
  answered each in about 2 ms, and all 84 outgoing packets match the
  monitor's submissions byte for byte, with valid TCP checksums; the
  link stayed up through the failure.
- Peer-to-guest delivery at the MAC. The guest's AWDL address was
  registered as the AWDL identity (the helper's identity request 5), and
  the peer's 36 unicast records to it (11 sequence numbers) contain
  no repeat within 20 ms: no retry train, so the identity ACKed them
  (§4.5).
- Guest broadcasts reach the peer: its session answers the guest's
  submissions to the IPv6 multicast address (30 in gate-2), which need
  no ACK.

**What fails** (*measured*): guest-to-iPhone unicast. In every saved
monitor capture (`air-send.pcap` of 224617, `mon-retest-115900.pcap`,
`mon-diag-145100.pcap0-2`, gate-2 — kexts from the `f2c4a38` era through
`e632c22`, plain data and QoS alike) the guest submitted 157 unicast
frames, all to `ca:a4:de:30:a2:4b`, and no ACK addressing the guest is
in any of them, while the same taps captured 1626 ACKs to other stations
(gate-2). Each submission is echoed exactly once — 11-byte radiotap,
present bits 15 and 17, flag `0x0001`, zero retries
(`IEEE80211_RADIOTAP_TX_FLAGS`, `IEEE80211_RADIOTAP_DATA_RETRIES`,
`IEEE80211_RADIOTAP_F_TX_FAIL`: the host's
`include/net/ieee80211_radiotap.h`), 64 ms to 1.1 s after submission in
gate-2. The handshake stalls on the
guest's SYN-ACKs.

**The rounds "where the phone ACKed" never proved a phone** (*measured*).
A captured ACK is a 10-byte frame whose only address is the RA — the
transmitter of the frame it acknowledges — so the sender is not in the
frame and the helper's `ack to guest` counters attribute by RA alone:
- `restart-20261220-184746`: 153 `ack to guest awdl` records,
  RA = the guest's `6a:46:9d:d1:12:86`. Guest unicast went to
  `ca:a4:de:30:a2:4b` in every capture that survives, so these ACKs are
  attributable at most to the device then holding that address; that
  round saved no capture to check further.
- Smoke run 2 (`restart-20261221-065732`): 74 ACKs with RA
  `02:73:b6:11:ac:22`, the probe's source, while every frame the probe
  injected was addressed to `da:ec` and its helper counters show that
  device on channel 149 throughout. Only the addressed receiver may ACK,
  so these are consistent only with the device then holding `da:ec` —
  the one piece of evidence that it ever acknowledged anything of ours.
  It cannot be pinned to a probe variant: the echoes renumbered the
  sequence numbers (`odd_status=225`).
- The probes' own ACK counters never worked: probe 3 attributes status by
  submitted sequence number (which the echoes renumber — `statuses=0`,
  `odd_status=225`), and probe 4 matched `TA == target` at byte 10 of a
  10-byte frame — its "the phone was not heard" verdict and zero ACKs are
  dead instruments, not absence; the same window's helper counters show
  the phone's frames on air.
What differs in the ACK rounds is which address was on the channel.
gate-2's capture holds no `da:ec` frames at all, and its one peer —
the device then holding `ca:a4` — ACKed no guest-sourced frame in any
round.

**The host path** (*read from code*: `crates/reims-wifi-radio/src/radio.rs`
and upstream Linux v7.3.9 from `git.kernel.org`, paths below relative to
`net/` and `drivers/net/wireless/mediatek/`; *measured*:
the round logs and captures. This host runs Fedora `7.3.9-ogc1.1.fc45`,
whose patch set was not diffed against the upstream files read, so a
Fedora-specific difference in what follows stays possible). The helper
injects each guest frame itself: `Monitor::send` prepends a fixed
16-byte radiotap header (present `0x0c`, rate 6 Mb/s, the channel's
frequency — no TX flags, so no `RADIOTAP_TX_FLAGS_NOACK`) and `sendto`s
an `AF_PACKET` `SOCK_RAW` socket, `O_NONBLOCK`, on the monitor vif
(`frame_socket`); gate-2's stats lines report `dropped 0` throughout, so
the kernel accepted everything the guest submitted. An AP vif anchor
holds the channel, without which the firmware schedules no transmit at
all (measured there: 14k injected frames, `tx_packets` stayed 0).

mac80211's monitor path marks every injected frame
`IEEE80211_TX_CTL_REQ_TX_STATUS | IEEE80211_TX_CTL_INJECTED`
(`mac80211/tx.c:2444`) and transmits it with no receiver-address station lookup
(`ieee80211_xmit(sdata, NULL, skb)`, `mac80211/tx.c:2595`), so the driver sees a
vif with no station and attaches the frame to the monitor vif's own wcid
(`mt76/mt792x_core.c:194`); `mt76_tx_status_skb_add` then tracks a unicast
against that wcid's packet-id table (`mt76/tx.c:122`, `mt76/tx.c:155`) and
the TXWI asks the firmware for a per-packet status
(`MT_TXD5_TX_STATUS_HOST`, `mt76/mt76_connac_mac.c:581`). That tracking is
not an ACK correlation the monitor can win: the frame is closed as received
only if the firmware's TXS event reports the ACK (`mt7921_mac_add_txs`,
`mt7921/mac.c:447`; `mt76_connac2_mac_add_txs_skb`,
`mt76/mt76_connac_mac.c:769`) — which is what withholds `F_TX_FAIL` from
the echo (`mac80211/status.c:318`). No unicast echo on this host ever
lacked `F_TX_FAIL`, none reported a retry, and none arrived off
cadence: no captured frame completed off a TXS. They completed off
mt76's stale scan, which finds a tracked frame `MT_TX_STATUS_SKB_TIMEOUT`
(`HZ/4`) old since its DMA completion (`mt76/tx.c:196`,
`mt76/mt76.h:494`) and closes it `MT_TX_CB_TXS_FAILED` (`mt76/tx.c:205`) —
a failure mt7921e reports as such, because its PCI `drv_flags` lack
`MT_DRV_IGNORE_TXS_FAILED` (`mt7921/pci.c:265`), the flag that would
turn a failed status into a reported ACK (`mt76/tx.c:103`). Whether the
firmware answers a monitor-wcid injection with an ACK at all is a
firmware question source cannot settle; the echo stream says it never
answered these frames. mac80211 echoes every completion to the monitor
interfaces — unconditionally while any tx-monitor exists
(`mac80211/status.c:1138`, `mac80211/status.c:943`). *Measured*, on the
host monitor captures of the 17:39–17:40 round: all 96 guest unicast
submissions to the peer echoed exactly once, 11-byte radiotap present
bits 15 and 17, flag `F_TX_FAIL`, zero retries, 58 ms to 158 ms later —
the `HZ/4` band, on the `mt792x_mac_work` scan cadence
(`mt76/mt792x_mac.c:29`, `mt76/mt792x.h:40`). gate-2's 102 echoes had
the same shape at 64 ms to 1.1 s, spreading as its backlog deepened; the
channel-cancel round's 1.4 s to 30.5 s, order-shrinking statuses are the
teardown flush — the forced `mt76_tx_status_check` at DMA reset
(`mt76/mt792x_dma.c:381`); 7 of that round's 18 attributable statuses
carry no flag, and it saved no capture, so that mix stays unattributed.
The echoes of submissions are the host's own TX-side records; nothing on
a monitor proves one reached the air (this radio's
TX counters were measured blind to monitor injection while an ESP32 tap
heard the frames). For broadcast, mac80211 itself marks a multicast
destination `IEEE80211_TX_CTL_NO_ACK` before the driver sees the frame
(`mac80211/tx.c:1324`), so mt76 does not track it (`mt76/tx.c:135`) and
completes it at DMA completion (`mt76/tx.c:305`); the echo path filters on
neither address nor that flag, so upstream source predicts a flagless
echo — and this host echoed none of the round's 8 807 broadcast
submissions at all. That last suppression is this host stack's, not
upstream source's, and cannot be attributed between Fedora's patch set
and the firmware from source here; it is pinned by the measurement.
Either way the conclusion stands: the echo is a status-timeout flush,
never an ACK indicator — its flag is structural for unicast and its
absence is total for broadcast — and the old candidate, "a status the
host cannot correlate with an ACK which reports failure whichever way
the air went", is now read in code rather than inferred.

**Ruled out as the main cause**:
- The guest's peer-window timing. The chronological replay of the kext's
  own `PeerSchedule` over the peer's 1628 sync frames (down counter, AW
  counter, 14-bit wrap, 2 s freshness, unspecified entries as unknown,
  offset 0 by `assumeZero`) held `shouldPauseData` for at most 9 of the
  102 submissions, and fifty jittered reruns gave the same split. A
  second replay rotates the schedule phase over all 16 slot offsets of
  the air clock and locks at best 11 of 132 submissions in gate-2 and 13
  of 168 in `mon-diag-145100.pcap0` — chance is 1/16 — so the sends
  follow no schedule slot at any assumed phase. The six sub-2 ms gaps are
  two clusters of three back-to-back submissions (t+39.2–39.3 s,
  t+86.8–86.9 s; `mon-diag-145100` shows the same in two clusters): one
  pump pass flushing its queue, which fits §5.2's probe pacing per pass
  rather than per frame. A schedule gate cannot explain 102 failures.
- Missing ACKs from the guest: the peer shows no retry trains (above).
- The helper's injection going silently missing, and a host monitor
  blind to peer ACKs: the channel-6 bench (below) had all four frame
  classes on the air, and its tap printed copies of every data frame
  sent; rerun beside an independent MacBook monitor, the helper's
  monitor captured 40 of 40 of the peer ACKs the sniffer captured. No
  ACK to a data frame has ever been confirmed on any monitor here
  because no captured peer ever sent one: the bench's AP received the
  unassociated senders' data and refused it with reason-6
  deauthentications and no ACK (below).
- Aggregates: the Dec 21 round's two incoming A-MSDUs, which the native
  decoder rejected, are handled by candidate `8055473`'s subframe walk;
  that fixed a receive gap, not the nonaggregated handshake.

**Withdrawn**, kept out of the conclusions: repeated guest sequence
numbers as retransmissions (they are submission plus status echo);
"the phone sent no AWDL actions" (an addr3 count); the burst-versus-
channel overlay that read unspecified entries as away and conflated
schedule generations; the claim that firmware enforces the peer's AWDL
schedule (the WTBL construction does not show it); the dating of the
Dec 21 link downs from callback history; "the guest never ACKs";
attributing the TCP session, the 36 unicast records and the ACKed rounds
to the address the smoke scripts called the owner's phone (in every
surviving capture the address holding TCP with the guest is
`ca:a4:de:30:a2:4b`);
"`da:ec:c1:0e:7a:7f` is the owner's phone, `ca:a4:de:30:a2:4b` is an
unrelated bystander, and there were exactly two iPhones" (at least three
AWDL addresses shared the channel, the owner names two nearby iPhones
for the Dec 21 sends, `da:ec` holds no session with the guest in any
capture, and an AWDL address is not a device's name); "earlier rounds
captured the phone's ACKs to the guest's injections" as proven sender;
the probes' ACK verdicts (their counters could not fire); and every use
of the guest frame's TX-status echo as a delivery or ACK indicator (it
is this driver's `HZ/4` status-timeout flush: see The host path).

*Read from code*: PV leaves `dataInFlight` at zero, reports TX BA state
only as Idle/Disabled, and turns off `serviceData`'s schedule pause and
departure budget through `completionReports=false`; PV unicast is paced
only by the probe (2 ms, with an early refill after fresh peer RX), and
`sendGate` and the doze threshold have no callers. Announcements and MIFs
are timed to the peer's AW; data is not.

**The channel-6 bench (2026-12-22)** measures the injection and
witness path free of the guest. `forensics/c6bench.py` and its rerun
`c6bench3.py` (rounds `round-logs/c6bench-20261222-152247` and
`round-logs/c6bench3-20261222-224938`, recorded in the Dec round's
provenance file) injected 20 frames of each class through the helper's
monitor vif on channel 6 toward the ESP32-C6's own SoftAP, from two
locally administered test MACs registered as the helper's station and
AWDL identities. Run 1's data classes flew with byte-reversed
frame-control words and the tap read them back as management; its
account survives for the probes only. Run 2 sent a broadcast probe and
a unicast probe from slot 0 and QoS and non-QoS data from slot 1
carrying the guest's own header fields, one class per tap window, with
identity slot, frame type and address 3 changing together. The rerun
changed one variable at a time after an idle tap window: a unicast
probe from slot 0 and one from slot 1, then QoS data carrying the
AWDL's fixed BSSID as address 3 from slot 0 and from slot 1 — and it
ran beside an independent witness, a MacBook capturing channel 6 in
monitor mode (`forensics/mac-sniffer/mac-capture.sh`; 20 MHz, frames
kept with their FCS, radiotap bad-FCS flag 0x40, 88261 frames over
90 s, no kernel drops).

All classes reached the air. The sniffer heard all twenty frames of
each of the rerun's four classes; the probe classes came exactly
twenty times each, the data classes about three hundred — one injected
data frame is retransmitted by the host card's MAC some fifteen times,
injected management is not (`tx_frames` equals the submissions,
`tx_dropped` 0) — which is what run 2's tap printed as a 577-copy
retry storm. And the C6 heard them: it answered the rerun's data with
240 reason-6 deauthentications — class 2 frame from a nonauthenticated
STA, the standard refusal of data from an unassociated sender — both
monitors capturing 120 toward each data sender.

The ACK question is settled for this bench's channel by the two
witnesses agreeing. Each captured exactly the same 40 ACKs: every
probe of both slots was ACKed (twenty per slot; on the sniffer all
forty pair one-to-one with their probe submission, gaps 480–481 µs),
and no data frame of either slot was ACKed on either monitor. The
idle window was ACK-free for both witnesses and no ACK ever addressed
a broadcast, so the card conjures nothing by itself. This host's
monitor therefore misses nothing of what ACKs on this air — its
capture matched the independent sniffer's frame for frame — and the
C6 simply does not ACK an unassociated sender's data: it receives it,
deauths it, and sends no ACK. The identity slot decides nothing within
this bench (slot-1 probes 20/20 ACKed, slot-0 data 0/20); the frame
type does — with address 3 still confounded with it (the probes carry
the AP's BSSID, the data the AWDL's). No ACK to a data frame has been
confirmed on any monitor here because no captured peer ever sent one,
not from blindness. Two run-2 readings retire: the C6 tap printed 18
of its received data-frame copies in the rerun and none of slot 0's
(its deauths prove it heard slot 0's data), so the tap's print path is
no census of what the C6 receives; and the sketch's `ack ap` counter
moved 4→396 across run 2 but 0→0 across the rerun with 40 ACKs sent
and 236 deauths on the air, so its semantics are opaque and its run-2
rise was no evidence about delivered data. The nine runs-1–2 stray
ACKs that followed our own broadcast probes (which no station ACKs)
did not recur: the rerun sent no broadcast and its idle window stayed
clean; why those nine paired with broadcast submissions is
unexplained.

What the bench decides: this host's injection path silently loses none
of the classes; the host monitor's ACK capture matches the independent
sniffer's exactly; this AP ACKs unicast probes from unauthenticated
senders of either identity kind and refuses their data with reason-6
deauths and no ACK; and the host card retries injected data
fifteen-fold, which the air shows even though the driver's `TX_FAIL`
echo says nothing (above). What stays open: an AWDL peer is not an
infrastructure AP, and whether the channel-149 silence toward the
guest is the iPhones' refusal or their absence needs a send beside the
sniffer at 5 GHz, which is the owner's call.

**The same MacBook, on the AWDL channel.** It watched channel 149 in
two four-minute windows around the failed send below, and nothing in
what it recorded needs an inference. It heard the guest's side of this
session wherever the guest transmits at large: 2643 and 2885 broadcast
Actions in the two windows, and 51 multicast data frames of the guest's
IPv6 mDNS. It heard the iPhone's unicast to the guest: 106 copies of
`ca:a4:de:30:a2:4b` → `aa:3f:75:94:19:5a` QoS data. It heard this
channel's ordinary noise: 1798 and 2293 ACKs and tens of thousands of
RTS, CTS and BlockAcks, and data frames by the thousand, every one of
them a local station's outside this AWDL cluster. It did not hear
one data frame from the guest to a single address: of the 976 QoS data
frames the guest submitted that session — 1952 copies, every submit
echoed twice at its own tap's monitor — not one appeared in either
window, none good and none bad-FCS, while its own broadcasts from the
same radio were heard by the thousands in the same files. No ACK heard
in eight minutes has the guest's address as its RA. (*Measured*: the
round's `host-monitor.pcap` and `macsniff-part3-20261222`'s `send/` and
`send2/` captures, hashes in `part3-hashes.txt`.) A radio that puts
5528 Actions and 51 multicast data frames of a session on the air and
none of that session's 976 unicast data frames is not a radio the
monitor missed; the same monitor heard that iPhone's 106 unicast data
frames to it in the same seconds. The iPhone's own MAC reads the same
way (*measured*, the guest tap): across the session it sent 17 RTSes to
the guest's address, and no CTS answered any of them — a tap's
visibility for firmware-emitted control responses is unread, but 17
RTSes are a station still aiming at the guest.

**The situation now**: the send was run on 2026-12-22, and it failed at
both endpoints. The owner tapped the guest in the iPhone's picker at
23:27:40; the phone showed *waiting* and then *failed*. In the guest,
`rapportd`'s Companion Link connect SYNed 4544→38888 with TCP backoff
for 14 s (26 tap copies) and died of `kTimeoutErr` at 23:27:54; the
guest SYN-ACKed the iPhone's connects to its port 192 some 40 times and
RSTed one, and the iPhone ACKed none of it. Our side counted everything
a success: the kext's `TxAccepted 1307, TxPending 0`, the helper's
`send` with no drop, the tap's echo of every copy; the MacBook,
hearing everything else of this session on this channel at these
minutes, heard none of it (above). So the plan's either-or is spent:
the iPhone refused nothing — it SYNs and RTSes toward the guest all
session and its TCP waits honestly — and no instrument blindness covers
the gap, because each of the two monitors here hears everything the
other's absence-of-evidence would need. The guest's unicast data dies
between the helper's accepted write and the air, inside our own data
TX path, which reports success at every step it owns. What stays open
is which step eats it, and the bench draws the boundary: an injected
unicast data frame has been confirmed on the air exactly once, on the
bench's channel 6 (the 40 of 40, both monitors), and the anchor that
lets this firmware schedule any transmit at all stands on the pinned
channel, 149 with the monitor in this session (radio.rs 28–31,
99–107) — the same anchor and monitor put this session's broadcasts on
that air by the thousand. Injected unicast on the session's own channel
has never been seen on air in six rounds. Why this radio emits the one
class there and not the other is not in the code we have read.

**One recommended change**: run the ch-6 unicast bench on channel 149,
helper's own `send`, no VM: twenty QoS data frames in the guest's shape
toward an AWDL address, a multicast data frame of the same shape as a
positive control of the class the air is known to carry there, the
MacBook watching, which this round proved it hears AWDL data at (106
frames). The bench's own trust is already established (40 of 40 on
channel 6, both monitors). If unicast reaches the air on 149 where the
session's did not, what eats it is something only the guest's own
submission path does differently — its queueing, its frame bytes, the
state the VM session leaves the radio in — and that becomes the next
read; if unicast injects are absent there too, the radio emits
injected unicast only on channel 6 and not on 149, a floor difference
measured for the first time, and the fix belongs in how the helper
holds and transmits on 5 GHz AWDL channels. A frame that cannot be
injected cannot be sent, so either answer moves the bug somewhere with
a name.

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
