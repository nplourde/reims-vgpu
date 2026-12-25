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
