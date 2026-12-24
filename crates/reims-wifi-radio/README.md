# reims-wifi-radio

## Current support and normal launch

The radio stack supports **Linux hosts only**, with the validated
x86-64 macOS 26.7.1 guest and MT7921K adapter. Windows and macOS hosts
are not supported for this integration; macOS remains the guest OS.
This scope does not change the graphics library's or VM manager's
cross-platform support policy.

The normal installed path is `scripts/install-ctl.sh`, followed by
reims-ctl's `--wifi host` configuration. reims-ctl starts and stops the
helper and supplies its socket path. The installed path, bidirectional
AirDrop and packaging guards have been validated on Linux; the milestone
is published on `guest-radio` at `95c0c1f90`.

Use [the radio architecture/status](../../docs/radio.md),
[the project checkpoint](../../docs/project-log.md), and
[the VM radio instructions](../../docs/qemu.md#x86-64-macos-guests-wi-fi)
for current operation and limits.

## Historical phase-1 scaffold notes (superseded)

The following preserves the original experiment notes. Its untested
assumptions, manual setup and "not yet wired" statements describe that
phase, not the current installed path. Do not use it as current setup
instructions.

Host-side paravirtual Wi-Fi radio for macOS guests (plan
`make-a-plan-for-polymorphic-puppy`). One instance per running VM: it owns the host's
wlan, keeps it on one channel, relays 802.11 frames to QEMU's `reims-wlan-pci` device
over a SEQPACKET socket, and keeps the guest's MACs registered in the firmware so the
radio hardware-ACKs unicast to the guest — the property the Phase 0 spikes proved **only**
an associated/STA-known MAC has (a plain monitor-injected frame to an unknown peer gets no
ACK, so the peer retries and drops it).

This is its own workspace, like `reims-ctl`: it builds on the host toolchain without the
library's `metal2vulkan` fetch.

### Build

Inside the `bazzite45` distrobox (nightly, matches the rest of the tree):

```sh
cd crates/reims-wifi-radio && cargo build --release
```

### Install (root, once)

Bazzite is Atomic: file capabilities survive in `/var/home` (not nosuid), so the helper
needs no setuid and no systemd unit. It keeps its MAC registration across VM restarts,
which a per-VM unit could not.

```sh
sudo install -m 0755 target/release/reims-wifi-radio ~/.local/bin/
sudo setcap cap_net_admin,cap_net_raw+ep ~/.local/bin/reims-wifi-radio
```

The host wlan must be off NetworkManager's books first (once, persists):

```sh
sudo nmcli device set wlo1 managed no
```

### Run

```sh
reims-wifi-radio --vm Tahoe
```

QEMU's `reims-wlan-pci` device connects to `$XDG_RUNTIME_DIR/reims-wifi-<vm>.sock`
(the device flag is `<vm>,socket=...` passed by reims-ctl once the QEMU patch lands).
Start the helper **after** NetworkManager is idle and **before** the guest boots so the
monitor vif is up when the guest's Airport kext probes.

### The two things this host proved the design on

* **Channel changes must recreate the vif.** On kernel 7.3.6 + MT7921, `set channel` on a
  live monitor vif leaves the radio deaf; `ip link` down/up does not heal it and `set
  channel` while down is EBUSY. `radio.rs` deletes and re-adds the vif (≈0.2 s) every
  change — hence channel is pinned and guest channel changes are rejected outside the
  CA TX allow-list: the Wi-Fi Direct social channels 1/6/11, 36/40/44/48 and
  149/153/157/161, all legal without DFS (`iw reg get`).
* **ACK needs firmware knowledge of the MAC.** `hostapd.rs` implements the two candidate
  ways to teach it; which one to keep is the Phase 1 experiment below.

### Open: how the guest's AWDL MAC gets an ACK (run against the iPhone)

`--registration` picks the mechanism; the default is `hostapd`.

`hostapd`: the helper starts hostapd on an AP vif broadcasting SSID **reims** (open, 5 GHz
ch 149). The guest joins it, so its *infrastructure* MAC is a real associated STA and is
ACKed. The *AWDL* MAC (enabled ~10 s later by the guest, a different address) is taught via
`hostapd_cli STA-ADD`. **Untested assumption:** that a `STA-ADD`ed STA that never 4-way
handshaked still yields hardware ACKs. Run with an iPhone advertising AWDL:

1. iPhone: hotspot on, and `awdl0` up (AirDrop open on the iPhone).
2. `reims-wifi-radio --vm Tahoe --registration hostapd`, capture on a second adapter.
3. From the guest, send unicast to the iPhone's AWDL MAC; check the air for the AP's retry
   of your frame (a retry means the iPhone ACKed and the AP forwarded; a drop means no).

`join` (fallback, and exactly what the S2 spike proved): a managed vif wearing the guest
MAC associates to an upstream network; the firmware learns the address from the association.
`--registration join` selects it; wire the SSID/PSK through when it is chosen for real.

hostapd is absent on Atomic hosts by default (`rpm -q hostapd` → not installed). Install
with `rpm-ostree install hostapd` (reboot) or ship a static build; until then
`--registration join` runs without it, and `--no-ap` runs the frame relay alone.

### Status (Phase 1 scaffold)

Implemented: nl80211 vif create/delete, monitor take-over + recreate-on-channel-change,
AF_PACKET TX/RX with the wlinject radiotap header, the SEQPACKET control/data protocol
(`wire.rs`, unit-tested), hostapd AP lifecycle + `STA-ADD`, NetworkManager guard, the CA
channel allow-list.

Not yet wired (needs the QEMU device, plan §"QEMU device"): a real `reims-wlan-pci` peer;
right now the helper will run and log but has no client until QEMU connects. The `join`
method's wpa_supplicant call path and `--registration join` SSID plumbing are scaffolded
but incomplete, by design, pending the experiment above.
