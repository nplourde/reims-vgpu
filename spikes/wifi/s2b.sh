#!/bin/bash   # run as: sudo bash s2b.sh
# S2 method (b): associate a managed vif wearing the "guest" MAC with the
# iPhone hotspot, generate unicast to that MAC, capture on the monitor vif.
# Retried unicast frames from the AP => firmware does NOT ACK for this MAC.
set -u
cd "$(dirname "$0")"

SSID='Nicolas Plourde’s iPhone'
GUEST_MAC=02:de:ad:00:00:01
PHY=phy0

# 0) keep NetworkManager off our wlan interfaces
tee /etc/NetworkManager/conf.d/wlan-unmanaged.conf >/dev/null <<'EOF'
[keyfile]
unmanaged-devices=interface-name:wlo*
EOF
systemctl reload NetworkManager 2>/dev/null || systemctl restart NetworkManager

# 1) managed vif wearing the guest MAC
iw dev wlo2 del 2>/dev/null
iw phy $PHY interface add wlo2 type managed
ip link set wlo2 down
ip link set wlo2 address $GUEST_MAC
ip link set wlo2 up

# 2) hotspot credentials
read -rs -p "hotspot password: " PW < /dev/tty; echo
wpa_passphrase "$SSID" <<<"$PW" > /tmp/hotspot.conf

# 3) fresh monitor vif on ch6 + capture
ip link set wlo1 down; iw dev wlo1 del; sleep 1
iw phy $PHY interface add wlo1 type monitor
ip link set wlo1 up
iw dev wlo1 set channel 6
iw dev wlo1 info | grep -i channel
rm -f /tmp/s2b.pcap
timeout 45 tcpdump -i wlo1 -s 0 -U -w /tmp/s2b.pcap &

# 4) associate with the hotspot
wpa_supplicant -i wlo2 -c /tmp/hotspot.conf -f /tmp/wpa.log -t &
sleep 10
AP=$(iw dev wlo2 station dump 2>/dev/null | awk '/^Station/{print $2; exit}')
echo "ASSOC AP=$AP"

# 5) force unicast to/from 02:de:ad:00:00:01 (hotspot net 172.20.10.0/28)
ip addr add 172.20.10.60/28 dev wlo2 2>/dev/null
ping -c 8 -i 0.4 172.20.10.1 >/dev/null 2>&1
ping -c 4 -i 0.4 -b 172.20.10.255 >/dev/null 2>&1
wait
echo "DONE. pcaps: /tmp/s2b.pcap  wpa log: /tmp/wpa.log"
