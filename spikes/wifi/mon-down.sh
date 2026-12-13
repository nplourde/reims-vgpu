#!/bin/bash
# Return the host radio to managed and down (run as root).
# Also removes any leftover second interface from S2.
set -eu
IF="${1:-wlo1}"
EXTRA="${2:-wlo2}"
STATEFILE=/tmp/reims-spike-wlo1-mac

if iw dev "${EXTRA}" info >/dev/null 2>&1; then
	iw dev "${EXTRA}" del
	echo "removed ${EXTRA}"
fi
# undo any address method (a) set on ${IF} (S2 leaves the original in STATEFILE)
if [ -f "${STATEFILE}" ]; then
	ip link set "${IF}" down 2>/dev/null || true
	ip link set "${IF}" address "$(cat "${STATEFILE}")"
	rm -f "${STATEFILE}"
	echo "restored ${IF} address"
fi
ip link set "${IF}" down 2>/dev/null || true
if ! iw dev "${IF}" info 2>/dev/null | grep -q "type managed"; then
	iw dev "${IF}" set type managed
	echo "${IF} -> managed"
fi
ip link set "${IF}" down
iw dev "${IF}" info | grep -E 'Interface|type'
