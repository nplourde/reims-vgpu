# Project log — the guest's radio

This is the compact tracker for the radio work. [radio.md](radio.md) is
the canonical architecture, evidence and limits document. Older
investigation plans and superseded diagnoses remain in git history;
they are not current blockers.

## Checkpoint — 2026-12-24

### Packaging follow-up

The radio lane and packaging guards are merged and published on
`guest-radio` at `95c0c1f90`. QEMU `74f13705fb` and the guest-driver
source `e632c22` are published as well. The normal Linux installed launch
was validated at both the artifact-refresh and guard checkpoints.
Local records are under `~/.cache/awdl-identity-vm/`:
`radio-packaging-audit-20261224/` holds the initial packaging acceptance;
`radio-prebuilt-guards-20261224/results.md` holds the subsequent installer,
visible boot, disk-safety and teardown results.

**Support scope:** Linux hosts only for this radio stack; Windows and
macOS hosts are not supported. The owner closed those host-validation
requirements as out of scope. Earlier records of pending Windows work
and the omitted macOS-host install/boot are historical, not open release
gates. The macOS VM's 28 guard tests on Apple Python 3.9.6/bash 3.2 remain
tooling-compatibility evidence, not macOS-host support. The graphics
library and VM manager retain their separate cross-platform policies.

The radio packaging follow-up adds offline guards for both radio sets'
inventory, hashes, full source IDs, build metadata and bundle/Mach-O
identity. They run in `cargo xtask check` and the installer's
pre-embedding step, without modifying the validated bundle files.
This covers G3's consistency gap, not the distinct problem of detecting
a consistently recorded but obsolete build. No claim of source freshness
or build reproducibility is made.

The graphics-only `make -C guest prebuilt-check` entry point is unchanged:
editing its hashed build inputs would require Mac rebuilds. Its radio
integration remains deferred; use the explicit radio guard documented in
[radio.md](radio.md). Linux installation and visible boot from
`95c0c1f90` passed; no additional phone retest was needed because the
validated radio artifact bytes were unchanged.

AirDrop discovery and transfers work in both directions on the tested
Linux/MT7921K host and x86-64 macOS 26.7.1 guest, with receipt confirmed
on each device. The final from-scratch boot passed. Retesting is closed;
the VM and helper have been stopped.

| piece | current state |
|---|---|
| Infrastructure Wi-Fi | Join, DHCP, IPv6 and Internet over the synthetic AP, NAT or bridge work (*measured*) |
| Bluetooth | Pairing and audio work; the advertising-address replay fixes the measured startup failure (*measured*) |
| AWDL | Bidirectional data and peer schedule tracking work on channel 149 (*measured*); general hopping is not validated |
| AirDrop | Discovery and transfers work both ways, receipt confirmed, including a fresh-boot retest (*measured*) |
| Universal Clipboard | Works both ways with an iPhone (*measured*) |
| Other Continuity and iPhone Mirroring | Not validated; AirDrop success does not establish them |

### What made AirDrop work

- **Unicast transmission:** `c03439ad6` gives injected unicast data the
  kernel's control-port protocol label, making the driver choose a
  valid rate. Independent channel-149 capture: 0/20 frames before,
  20/20 after, at 6 Mb/s. The frame bytes do not change.
- **Receive throughput:** `65615c705`, `fce291a66` and `33c92a466` split
  AWDL A-MSDUs in the helper before the transport's frame-size limits.
  No guest or QEMU buffer-size change was needed.
- **Bluetooth discovery:** QEMU caches the guest's advertising-set random
  addresses and replays them before enable when needed. The shim is
  integrated into the local QEMU `guest-radio` branch at `74f13705fb`,
  recorded by the main repository's `6d9f3b233` gitlink update.

### Measurements

| validation | result |
|---|---|
| Phone → VM, MB-scale photo | UPLOAD → decompression success: 1.71 s; guest awdl0 receive-byte increase 2,685,755 B; reported file size 2,451,150 B; receipt confirmed |
| VM → phone | UPLOAD: 19.4 s; guest awdl0 transmit-byte increase 7,590,444 B, about 3.1 Mb/s; receipt confirmed |
| Discovery, fresh boot `restart-20261224-071502` | Owner estimated about 30 s after opening the picker; guest endpoint advertised 32 s after awdl0 came up |
| From-scratch retest `restart-20261224-093945` | Endpoint advertised +33 s, awdl0 up +56 s, first upload +71 s after reboot command; owner reported immediate listing; small item completed in about 1.1 s |

Bulk timings exclude discovery and user interaction. Interface byte
counts include overhead and are not RF airtime measurements. The final
retest's wire interval was 49 ms for a small item; it is not another
MB-scale throughput measurement.

### Tested revisions and evidence

- Guest driver candidate: `e632c22`, with its existing aggregate decoder.
- Helper binary used for the final rounds:
  `reims-wifi-radio-amsdu-le-531538293`, built with the subsequent
  little-endian LLC fix `33c92a466`; the binary's name alone is not its
  complete source provenance.
- QEMU: `74f13705fb`, including the advertising replay shim and its
  follow-up wire-layout/completion fixes.
- Container checks and visible boots are recorded with hashes in the
  local report. This checkpoint adds documentation only and reruns no
  code checks.

Local evidence root: `~/.cache/awdl-identity-vm/`. The indexed provenance
and `report-20261223.md` (especially §§7–10) live under
`airdrop-retest-1221/qospacing-build-e632c22/`. Logs and captures stay
outside git; round directories retain their original names.

## Architecture and remaining limits

Keep the current split: AirportMtkWlan's PV HAL in the guest, the
synthetic infrastructure AP and radio relay in QEMU, and the host helper
owning the real Wi-Fi interfaces. Bluetooth gives the adapter to the
guest for the run. [radio.md](radio.md) describes each boundary.

- **Throughput closed on this hardware:** `6a36e0427` records mt76's
  minimum-rate injection ceiling. Keep the MT7921K and accept the measured
  VM-to-phone throughput; adapter replacement and host-driver patches are
  outside this task.
- **Portability:** only the named host/card/guest combination is validated.
  Other adapters and macOS guest private layouts would need their own
  checks if support is broadened. Windows/macOS hosts are outside the
  radio support scope, not a portability backlog. The helper has
  MT7921-specific channel/identity requirements; it is not yet a generic
  radio backend.
- **AWDL timing/capabilities:** the PV path lacks firmware completions and
  general channel hopping. Its advertised capabilities and private Tahoe
  ABI need review before broadening support, not speculative changes
  justified by a transfer failure that has been fixed.
- **Retune recovery:** `adfd0ef67` preserves the caller's confirmed
  identities across move, rollback and recovery, with fault-injection
  tests. The old tracker also required hardware retune/independent-ACK
  and guest-retune evidence. A fixed-channel cold boot and successful
  transfer do not satisfy that separate acceptance bar; do not claim it
  closed without the corresponding records.
- **Radio ownership:** preserve per-VM interface ownership and check
  interface-combination limits before attempting multiple VMs on one phy.
- **Unvalidated features:** other Continuity features and Mirroring remain
  separate work. No save/restore validation is planned for this setup;
  the owner does not use VM snapshots or suspend-to-file.

No new implementation or retest is scheduled at this checkpoint.
Architecture options discussed earlier (external devices, capability-based
backends) are directions for a later decision, not approved migrations.

## Teardown and resumption

The final IdentityPV VM and helper were stopped via the graphics QMP stop
request. The helper socket and owned radio interfaces were removed;
`wlo1` was returned to managed mode, administratively down as before.
Experiment-specific scratch was moved out of `/tmp/opencode` to
`~/.cache/awdl-identity-vm/archive/scratch-20261224-teardown/`.
Unrelated benchmark scratch was left untouched.

The launch scripts, built binaries, disk images and capture tools are
retained under the evidence root. Inspect their paths/hashes before
resuming; do not rebuild or restart merely to confirm this checkpoint.
The Mac sniffer's installed helper is retained; uninstalling its
privileged helper and sudo rule requires a separate owner action.

The Linux radio milestone is closed at published `guest-radio`
`95c0c1f90`, including the packaging guards; the QEMU gitlink and guest
source pin are published too. Later disposable validation VMs and their
registrations were removed, with logs retained and source disks
unchanged. Only Tahoe remains registered. The empty helper working
directory observed after those rounds came from unconditional hostapd
directory preparation, even though normal launches use `--no-ap`.
The helper now skips that preparation for relay-only runs, avoiding the
residue without deleting directories on shutdown. Pre-existing directories
and their contents are left alone; this is not a sweep of old runtime data.

The support-scope clarification changes no installed artifact.
The owner's unrelated `Cargo.lock` change remains intentionally
uncommitted; no further install, boot or phone validation is scheduled.
