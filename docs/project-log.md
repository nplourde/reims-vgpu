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

## Open gates

1. Make the guest's advertised AWDL schedule, posted availability
   events and physical channel residence agree.
2. Decide and report an honest paravirtual HT/VHT capability profile.
3. Retest after each AWDL change until the phone sends a data frame to
   the guest and a small AirDrop transfer completes.
4. Resolve the remaining infrastructure risks: retune rollback,
   interface-name collisions and Tahoe private-ABI version gating.

## Verification rules

- A guest claim ends in a visible cold boot; unit tests do not prove what
  macOS frameworks choose from device answers.
- Local packet capture proves host byte transparency, not over-the-air
  delivery. A peer's ACK or an independent receiver is required for that.
- The VM runs with its display and auto-login, never headless; its boot
  holds the GPU and does not overlap GPU work.
