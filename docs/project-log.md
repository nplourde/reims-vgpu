# Project log — the guest's radio

This is the compact tracker for the radio work. The complete current
architecture, implementation details, evidence, limits and references
are in [radio.md](radio.md). Historical investigation notes were
condensed here when the architecture document became canonical; the
branches and commits remain the detailed change record.

## Objective

Bluetooth and Wi-Fi working on the x86-64 macOS guest, with AirDrop,
Continuity and Mirroring working.

## Acceptance bars

| piece | done means | current state |
|---|---|---|
| Infrastructure Wi-Fi | Join, DHCP, stable link across scans, Internet over NAT or bridge | **Working**, measured |
| Bluetooth | Guest bluetoothd drives the host adapter; pairing and audio work | **Working**, measured |
| AWDL | `awdl0` tracks a real peer's schedule in both directions | One-way schedule tracking measured; inbound data open |
| AirDrop | Discovery both ways, then a completed transfer | Discovery listed both ways; transfer still waits |
| Continuity | Universal Clipboard and other peer features work | Universal Clipboard measured; others depend on AWDL |
| Mirroring | iPhone Mirroring shows the phone in the guest | Not started |

## Current architecture

See [radio.md](radio.md), which is the single source of truth for:

- Bluetooth's `usb-bt-hci` path and the unused emulated-controller/
  arbiter design;
- the paravirtual Wi-Fi card, synthetic AP, host radio helper and
  identity registration;
- AWDL control/data paths and the AirDrop discovery/transfer boundary;
- commands, diagnostics, test evidence, known limits and references,
  including OWL.

## Milestones

- **Bluetooth:** QEMU relays the host MT7921K USB adapter over usbfs;
  macOS 26.7.1 sees it as an external controller and headphones pair and
  play through the guest.
- **Infrastructure Wi-Fi:** the guest joins the synthetic open `reims`
  BSS, receives DHCP and reaches the gateway/Internet over NAT and a
  host bridge, with IPv6 and zero-loss runs recorded.
- **AWDL Stage 1:** the guest advertises and tracks a real peer on
  channel 149; stable window matching and re-lock were measured.
- **AirDrop discovery:** the guest is listed on the iPhone and the guest
  lists nearby iPhones. Discovery is Bluetooth-triggered; the guest's
  AirDrop Bonjour server starts after it hears the phone's AirDrop BLE
  advertisement.
- **Identity fix:** kext `0dd5a4e` keeps the AWDL identity registered
  across sync cycles. The live retest held it in all 45 samples over 15
  minutes with zero data-link downs.
- **Transfer investigation:** a full-length air capture during a phone
  send showed only broadcast announcements from the phone, no data frame
  addressed to the guest. The guest's announcements have no election-v1
  TLV and a zeroed HT capability TLV; these are investigation leads, not
  proven blockers.

## Architecture review

The current device split is sound: keep the Bluetooth HCI relay, the
synthetic Wi-Fi AP, explicit station/AWDL identities and the sticky
identity fix. A static review of the host helper and guest kext found
that the next work should fix contracts before treating announcement
differences as the AirDrop cause. No code or tests were changed by this
review.

### High-priority risks

- **Retune recovery can lose identities.** `Monitor::retune` can fail
  both the target recreation and rollback, while the main loop treats
  the error as recoverable. A later retry can snapshot only the
  partially live identities, even though the guest still believes both
  are registered. Preserve desired identities separately from live
  resources, distinguish a successful rollback from a failed one, and
  fail closed if the radio cannot be restored. Add a test for two failed
  recreations followed by a retry.
- **AWDL has multiple unsynchronised schedules.** Native availability
  events use a local 65.536 ms grid and the requested channel sequence;
  announcements advertise sixteen slots on one fixed channel; the
  helper applies channel changes only after a 900 ms settle and then
  recreates the radio. Establish one authoritative schedule and clock
  mapping. For the fixed-channel phase, the events, advertisements and
  physical channel must agree.
- **The private Tahoe ABI is not safely gated.** The kext reads
  `IO80211AWDLPeerManager` fields at build-specific offsets before
  validating the object layout. Support an explicit set of known builds
  and fail closed before any private dereference on unknown builds.

### Medium-priority risks

- **Capability answers contradict the PV radio.** The PV HAL reports no
  HT/VHT/HE hardware, while the Skywalk interface fabricates VHT
  capability data and the copied HT TLV is zeroed. Define an honest PV
  capability profile based on what the complete path can actually
  transmit and receive; do not copy a phone's capabilities merely to
  match its announcement.
- **Anchor names can collide.** The TX-anchor name keeps only a short
  prefix and can be identical for different VMs. Preserve the VM hash
  in every owned interface name, and enforce ownership of the physical
  radio: unique names alone cannot make two channel controllers safe on
  one phy.

The missing election-v1 TLV and zeroed HT TLV remain measured
differences, not proven causes of the phone's refusal to exchange data.
The Bluetooth-triggered discovery delay is observed, but its complete
reboot-delay explanation is still open; seeing another iPhone does not
prove which captured MAC belongs to it.

## Open gates

1. Preserve desired identities through retune failure and test complete
   rollback failure.
2. Make the guest's advertised AWDL schedule, posted availability
   events and physical channel residence agree.
3. Gate the Tahoe private ABI by supported build/layout before access.
4. Decide and report an honest paravirtual HT/VHT capability profile.
5. Remove anchor-name collisions and enforce one radio owner per phy.
6. Retest after each AWDL change until the phone sends a data frame to
   the guest and a small AirDrop transfer completes.

## Verification rules

- A guest claim ends in a visible cold boot; unit tests do not prove what
  macOS frameworks choose from device answers.
- Local packet capture proves host byte transparency, not over-the-air
  delivery. A peer's ACK or an independent receiver is required for that.
- The VM runs with its display and auto-login, never headless; its boot
  holds the GPU and does not overlap GPU work.
