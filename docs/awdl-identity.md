# Local PV AWDL identity experiment

This slice is local to the reims device experiment, not an upstream QEMU
contribution. It does not establish working AirDrop.

## Wire

The original helper Hello remains tag 1, version 1. An optional little-endian
u32 at byte 2 advertises bit 0, identities. Without it the new guest refuses
AWDL identity setup rather than claiming hardware activation.

Identity is tag 8, followed by u32 request, u8 kind (0 station, 1 AWDL),
u8 enabled (0/1), and six MAC bytes. Disabled requests use zero MAC bytes.
The body is exactly 12 bytes. Result is tag 9, followed by u32 request and
u32 status: 0 success, 1 invalid, 2 unavailable, 3 backend failure.
Group, zero enabled, host and conflicting identity addresses are refused.

QEMU maps the AWDL operation to BAR0 offsets 0x40 through 0x58, documented
in `vendor/qemu/include/hw/net/reims-wlan-pci.h`. It matches helper
completion tokens independently of guest tokens and ignores stale or
malformed replies. There is one outstanding AWDL operation. The guest
polls completion on its workloop instead of blocking it.

## Linux ownership

The helper owns two managed netdevs alongside its monitor and AP anchor.
No supplicant, association, credentials, raw MCU commands or kernel
extension are used. Each managed netdev registers one hardware address.
NetworkManager is asked to leave only these temporary netdevs and the
anchor unmanaged. Its asynchronous release must settle before link setup:
otherwise it can clear the AP's channel or take an identity down after
registration.

Rotation removes the old AWDL context, adds the new context and restores
the old one on failure. Failed removal or rollback ends the helper.
The explicit filter is updated only on confirmed setup; it never learns
retired addresses from subsequent outbound frames. Channel recreation
replays both registered identities before traffic resumes. Disconnect
removes both contexts and clears filters. QEMU reset closes the connection;
reconnect replays committed addresses, not an unconfirmed replacement.

## Evidence and remaining gates

On MT7921K 14c3:0608, Linux 7.3.9, C6 sender-completion measurements
showed 5/5 directed action completions to each registered identity, 0/5
to unrelated and removed addresses, station preservation through AWDL
rotation/disable, and recovery after 6 → 149 → 6. Monitor rekey alone
delivered directed frames but completed 0/5. These are different properties.
Reverse-direction action and non-QoS data were independently received
5/5 from each identity. Inbound no-DS data remains unverified: C6 rejected
the submission, so that run measured no Linux data reception.

Helper unit tests cover exact lengths, invalid fields, rotation, duplicate
requests, rollback, fatal rollback failure and retired-address filtering.
The local QEMU tests exercise asynchronous completion, malformed and stale
replies and legacy helper compatibility. The physical helper smoke test
checks enable/replace/disable, conflict rejection, retune replay and
disconnect cleanup, not ACKs.

Guest source is in `~/.cache/awdl-identity-guest`, branch
`steelbrain/awdl-identity`, based on `4d6e2e7` without channel-6-only scans.
The helper incorporates the existing c6-scan radio/anchor prerequisites;
the original worktree and owner's local AWDL edits are unchanged.
The guest is built with Tahoe's Xcode in a disposable disk overlay.
No library, video, firmware or VM-manager code is changed, so their
unrelated full-workspace checks are not part of this experiment.

At the current gate the helper passes 20 tests and warning-denied clippy;
QEMU's four WLAN device tests and wire codec tests pass. The latest guest
build UUID is `2B748205-B33B-3EBB-B02F-76D06511B5C7`, compiled with Xcode
26.5 in Tahoe 26.7.1. The preceding boot exposed the separate WCL
`arpcom.ac_enaddr` station-address update; the latest build copies it
before publishing the station, as the bare-metal HAL does.

The end-to-end AWDL enable remains to be exercised from a logged-in GUI
session. The test boot reached SSH and loaded the expected kext, but its
console belonged to root and AirDrop sync was disabled; SSH app launches
were denied by the GUI session boundary. Do not route around that with
guest sudo or daemon changes. Actual retune latency, inbound AWDL data,
real-peer interoperability and repeated bidirectional file transfers
remain unproven. The existing 900 ms channel settling policy is unchanged.

### Experimental QEMU packaging

Use the complete QEMU packaging steps, not just configure and ninja.
`reims-vgpu-compile` from the same library dist tree must be beside the
QEMU executable; `rt_platform::stage::helper_run` resolves it there.
The first experimental build omitted this copy. The guest loaded its
kext and answered SSH, but its console viewer was blank and no GUI login
completed. Installing the helper corrects the packaging defect; whether
it fixes that screen still needs the restarted guest's observation.
Enable slirp explicitly on this host for the management SSH forwarding.

Also keep test Wi-Fi injection separate from the VM manager's automatic
kext provisioning: when `[wifi]` is configured, `reims-ctl start` replaces
an OpenCore WLAN executable that differs from its embedded set. The local
test instead starts its helper explicitly and adds `reims-wlan-pci` with
`--extra-args`, using the cloned OpenCore image with the experimental kext.

### The test guest's GUI session

AWDL's real enable comes from the logged-in user's frameworks, so a test
boot needs a user session, not a root console. The test overlay's guest
now has auto-login enabled, so a boot lands at the desktop by itself;
keep it that way for future experiment disks, and ask for an
already-prepared auto-login image rather than asking the owner to log in
through a viewer.
