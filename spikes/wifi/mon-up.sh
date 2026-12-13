#!/bin/bash
# Put the host radio in monitor mode on one channel (run as root).
# Phase 0 spike step S1, first command. The host must not use wlo1 (it is
# on wired br0); we refuse if NetworkManager has it connected.
#
# A channel change on a live monitor vif leaves the MT7921 deaf (measured
# 2026-12-13, kernel 7.3.6): iw set channel is rejected EBUSY when the link
# is down, and accepted-but-RX-deaf when up, and down/up does not fix it.
# The only recipe that works is to delete and re-add the monitor vif, so we
# always start from scratch.
set -eu
IF="${1:-wlo1}"
CH="${2:-149}"
PHY=$(iw phy | awk '/^Wiphy/{print $2; exit}')

if nmcli -t -f DEVICE,STATE device status 2>/dev/null | grep -q "^${IF}:connected"; then
	echo "ERROR: ${IF} is connected via NetworkManager; disconnect it first" >&2
	exit 1
fi
ip link set "${IF}" down 2>/dev/null || true
iw dev "${IF}" del 2>/dev/null || true
sleep 1
iw phy "${PHY}" interface add "${IF}" type monitor
ip link set "${IF}" up
iw dev "${IF}" set channel "${CH}"
iw dev "${IF}" info | grep -E 'Interface|type|channel'
