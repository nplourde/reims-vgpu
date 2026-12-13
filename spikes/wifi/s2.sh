#!/bin/bash
# S2: make the hardware ACK unicast frames addressed to MAC X, so an AP's
# probe responses to our injected probes get acknowledged and stop being
# retried. Try a, then b, then c; the first method where the retries stop
# is what the host helper will use for the AWDL MAC.
#
#   sudo ./s2.sh a 02:aa:aa:aa:aa:aa [wlo1] [wlo2]      # method (a)
#   sudo ./s2.sh b 02:aa:aa:aa:aa:aa [wlo1] [wlo2]      # method (b)
#   sudo ./s2.sh c 02:aa:aa:aa:aa:aa [wlo1] [wlo2]      # method (c)
#   sudo ./s2.sh clean [wlo1] [wlo2]                    # undo everything
#
# Method (a) sets X on the monitor interface itself, so the address wlo1
# had before is saved to STATEFILE and restored by clean (and by a later
# b/c, which need wlo1 not to squat on X).
set -eu
STATEFILE=/tmp/reims-spike-wlo1-mac
ACT="$1"

wlo1_mac() { cat "/sys/class/net/${1}/address"; }

save_addr() { # $1 iface; only the first save wins
	[ -f "${STATEFILE}" ] || wlo1_mac "$1" > "${STATEFILE}"
}

restore_addr() { # $1 iface
	[ -f "${STATEFILE}" ] || return 0
	local orig
	orig=$(cat "${STATEFILE}")
	if [ "$(wlo1_mac "$1")" != "${orig}" ]; then
		ip link set "$1" down
		ip link set "$1" address "${orig}"
		ip link set "$1" up
		echo "restored ${1} address ${orig}"
	fi
	rm -f "${STATEFILE}"
}

show_combos() {
	echo "--- ${1}: allowed interface combinations ---"
	iw phy phy0 info | sed -n '/valid interface combinations/,/^\t\t\* #channels/p'
}

case "${ACT}" in
a)
	IF="${3:-wlo1}"
	MAC="$2"
	save_addr "${IF}"
	ip link set "${IF}" down
	ip link set "${IF}" address "${MAC}"
	ip link set "${IF}" up
	echo "method (a): monitor ${IF} address set to ${MAC} (re-set the channel if needed)"
	iw dev "${IF}" info | grep -E 'Interface|type|channel|addr'
	;;
b|c)
	IF="${3:-wlo1}"
	EXTRA="${4:-wlo2}"
	MAC="$2"
	# wlo1 must not still carry X from a previous method (a)
	restore_addr "${IF}"
	show_combos "before adding ${EXTRA}"
	iw dev "${EXTRA}" info >/dev/null 2>&1 && iw dev "${EXTRA}" del
	if [ "${ACT}" = b ]; then
		iw phy phy0 interface add "${EXTRA}" type managed
	else
		iw phy phy0 interface add "${EXTRA}" type __ap
	fi
	ip link set "${EXTRA}" address "${MAC}"
	ip link set "${EXTRA}" up
	if [ "${ACT}" = b ]; then
		echo "method (b): ${EXTRA} (managed, not associated) up with address ${MAC}"
	else
		echo "method (c): ${EXTRA} (AP type, no hostapd, so nothing is beaconing) up with address ${MAC}"
	fi
	iw dev "${EXTRA}" info | grep -E 'Interface|type|addr'
	echo "note: ${IF} may have dropped off channel; re-run: iw dev ${IF} set channel 149"
	;;
clean)
	IF="${2:-wlo1}"
	EXTRA="${3:-wlo2}"
	if iw dev "${EXTRA}" info >/dev/null 2>&1; then
		iw dev "${EXTRA}" del
		echo "removed ${EXTRA}"
	fi
	restore_addr "${IF}"
	;;
*)
	echo "usage: $0 a|b|c <mac> [wlo1] [wlo2] | clean [wlo1] [wlo2]" >&2
	exit 2
	;;
esac
