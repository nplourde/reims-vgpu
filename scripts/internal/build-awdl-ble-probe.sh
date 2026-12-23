#!/usr/bin/env bash
#
# build-awdl-ble-probe.sh - build the AWDL Bluetooth LE probe.
#
# Builds crates/reims-wifi-radio's awdl-ble-probe with its test-bin
# feature. The bin names itself under that required feature, so a
# normal `cargo build` of the workspace never builds it; nothing here
# joins one. Nothing is installed and no service is touched: the
# binary lands in the workspace's target directory, and the run lines
# printed at the end of this script are run from the host.
#
# The probe needs root for the raw HCI socket, and a Bluetooth adapter
# that is present, up, and not rfkill-blocked; `awdl-ble-probe radio`
# needs neither and prints the adapters and their block states. The
# probe clears nothing itself: it names the switch to clear and never
# touches the guest's wlan switch.
#
# Environment:
#   CARGO   the cargo to use. Default: cargo from PATH.
#   FLAGS   extra cargo flags, e.g. --release.
set -euo pipefail

cd "$(dirname "$0")/../.."        # the repository root
cd crates/reims-wifi-radio

CARGO="${CARGO:-cargo}"

# The pinned toolchain lives in rust-toolchain.toml at the root;
# cargo from PATH is the rustup shim that reads it.
"$CARGO" build --features test-bin --bin awdl-ble-probe ${FLAGS:-}

PROFILE=debug
if [[ "${FLAGS:-}" == *--release* ]]; then
    PROFILE=release
fi
BIN="$(pwd)/target/$PROFILE/awdl-ble-probe"

echo "built: $BIN"
echo
echo "check the radio, then run the probe (root for the raw HCI socket):"
echo "  sudo \"$BIN\" radio"
echo "  sudo \"$BIN\" status"
echo "  sudo timeout 130 \"$BIN\" start <awdl-mac> --duration 120"
