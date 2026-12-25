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
| Handoff | Works both ways with an iPhone: Safari activities continued in each direction with receiver confirmation (*measured*) |
| Continuity Camera | Photos and document scans work from an iPhone into the guest with confirmed, readable results (*measured*); webcam use not validated |
| iPhone Mirroring | Eligibility not assessed; no implementation or session validation yet |
| Other Continuity | Not validated; select individual features before defining implementation work |

## Radio roadmap — 2026-12-24

This roadmap covers the Linux-host radio integration, not the graphics
library's platform roadmap. Milestones below distinguish implementation,
validation, publication and proposed work; a proposed round is not
authorization to install, boot a VM or operate the owner's phone.

### Completed baseline

- **Transport and user-visible radio features:** infrastructure networking,
  Bluetooth pairing/audio, bidirectional Universal Clipboard and AirDrop,
  with the evidence and timing limits recorded below.
- **Normal installation and packaging:** tested guest artifacts carried by
  reims-ctl, advertising shim and helper fixes published, Linux installer
  and visible normal-path boot passed at `95c0c1f90`.
- **Packaging consistency guards:** 28 guard tests and 59 xtask tests
  passed; source freshness and reproducible builds are not established.
- **Support scope:** Linux-only radio hosts documented and published on
  `guest-radio` at `8a19a1a4d`. Windows/macOS-host radio validation is
  out of scope, not a pending milestone.
- **Throughput:** accepted on the existing MT7921K. The measured
  ~3.1 Mb/s VM-to-phone result is not an open tuning task.

### M1 — land the runtime-directory prevention fix

**State:** installed. The commit landed on `guest-radio` with its
fast-forward to `17a4e31a4` and is in the installed
`2026-12-24.17a4e31` helper; nothing is pushed. The two VM rounds run
after the install created no `reims-wifi-<vm>` runtime directory while
their helpers ran and left none after a clean stop.

The helper no longer prepares an unused hostapd directory in `--no-ap`
or other non-hostapd runs. All 54 helper/probe tests, formatting and
clippy passed; the three new filesystem tests cover absent directories,
preserved contents/permissions and optional hostapd creation/errors.

**Exit:** review the exact diff and required helper checks, then merge
and publish when authorized. Keep the installed version distinguished
from committed source; install only in an owner-approved update window.
No new directory-deletion scheme, VM round or phone retest is implied.

### M2 — validate Handoff, then fix only demonstrated gaps

**State:** complete 2026-12-24. Bidirectional Safari Handoff passed
between the owner's iPhone and an x86-64 macOS 26.7.1 guest on the
installed `95c0c1f90` stack (QEMU `20261224-143318-95c0c1f90`):
phone → VM (apple.com) was seen as the VM Dock tile, invoked there,
and completed with the VM Safari at the intended URL; VM → phone
(example.com) was seen as the iPhone App Switcher tile and loaded on
the phone, receiver-confirmed. The booted guest carried the validated
WLAN build and BT build as loaded kext identities. No failure stage
appeared, so no code change followed the round. The round also found
the standing Tahoe image still carrying an older WLAN build, addressed
as an image-refresh task, not a renewal defect: the pre-start renewal
compares executable bytes and Tahoe had simply not started since the
validated set was installed. Evidence:
`~/.cache/awdl-identity-vm/handoff-milestone-20261224/` (local).

1. Check the chosen app's Handoff prerequisites, supported guest/device
   versions, account/settings and nearby-device conditions with the owner.
   Account sign-in and security prompts remain owner actions; no account
   or token data belongs in committed evidence.
2. In an approved visible disposable VM round, use one supported app
   (Safari is the proposed candidate) and a benign page chosen by the
   owner. Keep original disks and the existing radio hardware unchanged.
3. Test phone → VM and VM → phone separately. Record advertisement/UI
   visibility, invocation, opened content and owner confirmation.
   Seeing a peer or a listening socket is not successful Handoff.
4. If a direction fails, identify the first failed stage: prerequisites,
   discovery, session establishment or app continuation. Change code only
   when logs or a reproducer establish a defect in our path.

**Exit:** both directions continue the chosen activity with receiver
confirmation and a recorded build/configuration, or a precise external
prerequisite blocker is documented. A blocker is not a pass. Confirm
normal shutdown returns both radios; regression checks are selected from
actual changes, not an automatic repeat of every completed AirDrop round.

### M3 — qualify iPhone Mirroring before implementation

**State:** proposed feasibility gate, not a promised supported feature.

Check the feature's documented hardware/model, OS, regional, account and
security prerequisites against the actual guest and phone. Record what
is supported and what the VM really provides; a configured Mac model
does not prove the guest has the required hardware/security capabilities.
Do not infer eligibility from working AirDrop or Universal Clipboard.

**Exit:** an evidence-backed proceed/no-go assessment. If unsupported
platform or security requirements block the VM, record the limit rather
than bypassing them or starting speculative radio changes. Read-only
qualification can precede M2 if it requires no new run or account action.

### M4 — validate a Mirroring session, only if M3 permits it

**State:** conditional; no implementation task is scheduled.

In a separately approved window, assess normal setup, a live displayed
phone session, input delivery, disconnect/reconnect and clean shutdown.
Use the supported system flow, without recording personal phone content.
Measure latency/frame delivery only after functional success; the
accepted adapter ceiling remains a constraint, not an invitation to
reopen hardware selection or mt76 work.

**Exit:** an actual usable session with owner confirmation and measured
limitations, or a bounded failure report. Do not call discovery alone
Mirroring support.

### M5 — Continuity Camera: photos and scans

**State:** complete 2026-12-24. Take Photo and Scan Documents both
passed between the owner's iPhone and an x86-64 macOS 26.7.1 guest on
the installed `17a4e31a4` stack (QEMU kept at
`20261224-143318-95c0c1f90`): TextEdit offered the iPhone, the phone's
camera and document scanner opened on invocation, and both results
arrived in the guest document — a full-resolution 1440×1920 JPEG that
decoded and re-rendered after save and reopen, and a one-page,
auto-corrected, legible scan PDF — receiver-confirmed by the owner and
verified as saved bytes. One guest observation: the offer appeared only
after the guest's `com.apple.mediacontinuityd` agent was started by
hand (active count zero before it; no crash after). No failure
occurred in our path; the radios carried discovery and both transfers.
Webcam streaming was outside the milestone. Evidence:
`~/.cache/awdl-identity-vm/continuity-camera-m5-20261224/` (local).

### Deferred, not release blockers

- Other Continuity features: Continuity Camera photos and scans were
  chosen, defined and validated as M5 above. The remaining features
  still need individual acceptance bars before becoming milestones.
- General channel hopping, broader guest builds/adapters, multi-VM radio
  ownership and the old hardware retune/ACK validation remain bounded by
  the known limits below; they are not silently marked complete.
- Source freshness/reproducibility and graphics Makefile integration of
  radio checks remain separate packaging improvements.
- No hardware replacement, driver-rate patch, architecture migration,
  Windows/macOS-host radio validation or save/restore project is planned.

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

The roadmap above proposes the next feature gates; no new feature
implementation or phone round has been authorized by updating this file.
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

The Linux radio baseline is validated at `95c0c1f90`, with support-scope
documentation published on `guest-radio` at `8a19a1a4d`; the QEMU gitlink
and guest source pin are published too. Later disposable validation VMs and their
registrations were removed, with logs retained and source disks
unchanged. Only Tahoe remains registered. The empty helper working
directory observed after those rounds came from unconditional hostapd
directory preparation, even though normal launches use `--no-ap`.
The local fix `867174989` skips that preparation for relay-only runs,
avoiding the residue without deleting directories on shutdown. It is not
yet merged or installed. Pre-existing directories and their contents are
left alone; this is not a sweep of old runtime data.

The support-scope clarification changes no installed artifact.
The owner's unrelated `Cargo.lock` change remains intentionally
uncommitted; no further install, boot or phone validation is scheduled.
