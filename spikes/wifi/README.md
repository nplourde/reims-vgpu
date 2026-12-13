# Phase 0 spikes: can the MT7921 be our fake radio?

Runbook for S1-S3 of the plan (`~/.claude/plans/make-a-plan-for-polymorphic-puppy.md`).
Everything here runs on the host. `sudo` for the marked steps; an iPhone
with AirDrop on is needed for S1. `tshark` is at
`/home/linuxbrew/.linuxbrew/bin/tshark` (not in root's PATH - use the full
path). Fill in the results table at the bottom as you go.

Tools here:
- `mon-up.sh [wlo1] [149]` - monitor mode on one channel (sudo)
- `mon-down.sh` - back to managed, down (sudo)
- `wlinject` - radiotap injector: `probe` (with any source MAC) or `raw` hex
- `s2.sh a|b|c|clean` - the three ACK methods

## S1: radio basics

1. Monitor on 149 (sudo). If the radio is RF-killed (GNOME Wi-Fi off),
   `nmcli radio wifi on` first (and `nmcli device set wlo1 managed no`
   so NetworkManager keeps its hands off):

   ```
   sudo ./mon-up.sh wlo1 149
   ```

2. iPhone: AirDrop -> "Everyone", unlock, keep awake. Capture 20 s to a
   world-readable file (sudo), and check the AWDL frames are there:

   ```
   sudo timeout 20 tcpdump -i wlo1 -s 0 -U -w /tmp/s1.pcap
   /home/linuxbrew/.linuxbrew/bin/tshark -r /tmp/s1.pcap \
     -Y 'awdl || frame contains 7f:00:17:f2:08 || wlan.bssid == 00:25:00:ff:94:73' \
     | head -20
   ```

   (`frame contains` needs *unquoted* hex on Wireshark 4+: quotes make it a
   literal ASCII string that can never match.)

   Expected: AWDL action frames from the iPhone (sa is its AWDL MAC, a
   locally administered address). Zero frames = S1 fail (wrong channel:
   AWDL sync frames may sit on 6; repeat with `sudo ./mon-up.sh wlo1 6`).

3. Injection: from a second root shell, inject one probe from a marker MAC,
   while a capture runs:

   ```
   sudo rm -f /tmp/s1-inject.pcap   # tcpdump cannot reopen a stale one (SELinux)
   sudo -v
   sudo tcpdump -i wlo1 -s 0 -U -w /tmp/s1-inject.pcap &
   sudo ./wlinject wlo1 probe --src 02:de:ad:00:00:01 --chan 149
   sudo kill %1
   /home/linuxbrew/.linuxbrew/bin/tshark -r /tmp/s1-inject.pcap \
     -Y 'wlan.sa == 02:de:ad:00:00:01' \
     -T fields -e frame.number -e frame.time_epoch -e wlan.fc.type_subtype
   ```

   If the frame is not in the capture, injection does not work: S1 fail.

4. Inject-to-air latency: compare the wall clock at the `wlinject` prompt
   with `frame.time_epoch` above (second precision is enough; note the
   `sent ... f/s` line wlinject prints).

## S2: will anyone ACK the guest's MAC? (the go/no-go spike)

No active-monitor capability, so unicast frames to the guest's MAC may
never be ACKed - the peer then retransmits forever. This tests which setup
makes the hardware ACK frames addressed to a chosen MAC.

Setup, once:

1. AP-under-test on 149 if you can (iPhone hotspot with "Maximize
   Compatibility" off usually picks 149-161 in Canada; otherwise any AP,
   then use its channel for everything below, TX-allowed channels only:
   6, 44, 149). Find its channel:

   ```
   sudo timeout 10 tcpdump -i wlo1 -s 0 -U -w /tmp/s2-ap.pcap
   /home/linuxbrew/.linuxbrew/bin/tshark -r /tmp/s2-ap.pcap \
     -Y 'wlan.fc.type_subtype == 0x08' -T fields \
     -e frame.time -e wlan.sa -e wlan.ds.current_channel 2>/dev/null | sort -u | head
   ```

2. Capture while injecting probes from MAC X = `02:de:ad:00:00:aa` (sudo).
   Authenticate first (`sudo -v`) so the backgrounded tcpdump never stops
   waiting for a password:

   ```
   sudo -v
   sudo tcpdump -i wlo1 -s 0 -U -w /tmp/s2.pcap &
   sudo ./wlinject wlo1 probe --src 02:de:ad:00:00:aa --chan <CH> \
     --count 20 --interval-us 250000
   sudo kill %1
   ```

3. Read the verdict (probe responses = subtype 0x05, addressed to X):

   ```
   /home/linuxbrew/.linuxbrew/bin/tshark -r /tmp/s2.pcap \
     -Y 'wlan.fc.type_subtype == 0x05 && wlan.da == 02:de:ad:00:00:aa' \
     -T fields -e frame.number -e wlan.sa -e wlan.fc.retry -e wlan.seq
   ```

   - One response per probe, `retry` = 0 -> ACKs work with the current
     setup. This is the method the helper uses. Stop.
   - Same `wlan.seq` repeated with `retry` = 1 -> the AP retransmits
     because nothing ACKed. Next method.
   - **No responses at all** -> the AP ignored the probes (out of range,
     wrong channel, or it filters our frame - e.g. probes without a
     Supported Rates element, which wlinject now includes). Not a verdict
     on ACKs; fix the cause and rerun before counting this method as
     failed.

Methods, in order (monitor must already be up; after `b`/`c` re-set the
monitor's channel, it can drift when a second interface is created):

- **(a)** monitor interface itself carries X (s2.sh saves wlo1's original
  address and restores it on `clean`, `b`, `c`, or `mon-down.sh`):

  ```
  sudo ./s2.sh a 02:de:ad:00:00:aa wlo1
  sudo iw dev wlo1 set channel <CH>
  ```

- **(b)** monitor + managed interface (up, not associated) with X:

  ```
  sudo ./s2.sh clean wlo1 wlo2
  sudo ./s2.sh b 02:de:ad:00:00:aa wlo1 wlo2
  sudo iw dev wlo1 set channel <CH>
  ```

- **(c)** monitor + AP-type interface with X, no hostapd, so it beacons
  nothing:

  ```
  sudo ./s2.sh clean wlo1 wlo2
  sudo ./s2.sh c 02:de:ad:00:00:aa wlo1 wlo2
  sudo iw dev wlo1 set channel <CH>
  ```

  `b` and `c` first print the card's allowed interface combinations: if
  `interface add` fails there, this method is *not supported by the
  hardware*, which is a different outcome from "did not help" - write
  down which one happened.

If none of (a)/(b)/(c) stops the retries: STOP the whole approach per the
plan (AirDrop would depend on peers retrying). Next step is a card with
active monitor or a USB adapter.

Cleanup: `sudo ./s2.sh clean wlo1 wlo2 && sudo ./mon-down.sh`

## S3: frame rates

Injection rate (this machine only, no second radio needed):

```
sudo ./wlinject wlo1 probe --src 02:de:ad:00:00:02 --chan 149 \
  --count 1000 --interval-us 0      # max rate burst
sudo ./wlinject wlo1 probe --src 02:de:ad:00:00:02 --chan 149 \
  --count 1000 --interval-us 1000   # ~1000 f/s steady
```

Record the `f/s` wlinject prints and any `sendto` errors. RX-side capture
loss at the same rate needs a second receiver; with only this radio we
approximate it by self-capture during the 1000 f/s run (count your own
frames in the capture; mac80211 may not loop back its own TX, in which
case note "needs USB sniffer" and defer exact loss to Phase 1, where real
iPhone traffic measures it end to end).

## Driver facts learned so far (2026-12-13, kernel mt7921e)

- **Channel changes**: `iw set channel` is rejected EBUSY while the link is
  down, and is *accepted but leaves RX deaf* while up after traffic ran;
  the deafness **survives `ip link` down/up**. The only working recipe is
  **delete + recreate the monitor vif** per channel change (`iw dev wlo1
  del && iw phy phy0 interface add wlo1 type monitor && ip link set wlo1
  up`) - verified on 149/6/36. The helper must vif-cycle (~0.2 s) on every
  channel change.
- **Injection works**: wlinject frames reach the air. Proof: the capture
  echoes them back with the *driver's* TX-complete radiotap (Data Rate
  70 Mb/s where we asked for 6 Mb/s - an AF_PACKET tap copy would be
  byte-identical), without `dbm_antsignal`, while real RX frames carry it.
  `tx_packets` on the monitor netdev does NOT count injections.
- **The three routers audible on 149** (CommScope/Arris ISP mesh nodes)
  beacon hidden/wildcard primary BSSes and ignored our wildcard probes -
  useless as S2's AP-under-test. The iPhone hotspot (ch 6) was used instead.
- **iPhone hotspot BSSID rotates** every time the hotspot is (re)enabled
  (`52:b3:31:...` -> `3e:1d:b1:...` -> `b2:82:5b:...` in one session): scan
  by SSID, never hard-code the BSSID. The iPhone goes fully silent (AP and
  AWDL) when the display sleeps - keep auto-lock off during tests.
- **OPEN RISK**: the iPhone hotspot ignored correctly-formed directed probe
  requests injected via monitor (3/3 no answer, iPhone awake/beaconing).
  Suspected cause: mt76 rewrites the injection rate (radiotap asked 6M, TX
  status 70 Mb/s VHT) and Apple APs may drop management frames not at basic
  rates. Injected data/action frames still need answering in production, so
  Phase 1 must re-test that injected frames elicit peer responses.
- **S2 RESULT (GO)**: a managed vif `wlo2` wearing MAC `02:de:ad:00:00:01`
  WPA2-associated to the hotspot (ch 6) while the monitor vif captured:
  76 unicast data frames AP->guest MAC, **retry bit set on 0 of them** =>
  MT7921 firmware hardware-ACKs unicast for a MAC it learned via BSS
  registration, with no driver cooperation. Production registration
  mechanism (helper's own AP STA entry vs nl80211 add_sta vs a quiet join)
  is a Phase 1 design task. Evidence /tmp/s2b.pcap, script s2b.sh.
- AWDL: iPhone master indications (source `12:ea:f5:67:bc:c7`, 65 ms
  cadence) seen on 149, matching the plan's expectation that 149 works.

## Results

| Item | Result |
|---|---|
| S1 AWDL frames from iPhone (channel used) | PASS - master indications on 149 (2026-12-13) |
| S1 injection seen on air, latency | PASS - TX-status echo proves air TX (2026-12-13) |
| S2 winning method (a/b/c/none) | **GO via (b)+(managed join)**: fw ACKs unicast for a MAC it learned by associating a managed vif with that MAC; 76 unicast AP->guest frames, 0 retries (/tmp/s2b.pcap) |
| S2 AP-under-test, channel | iPhone hotspot "Nicolas Plourde’s iPhone", 2.4 GHz ch 6, BSSID rotates (was b2:82:5b:9c:03:03) |
| S3 max inject rate, 1000 f/s run, self-capture | self-capture echo is NOT a line-rate proof (queue accepts 550k f/s, echoes "done" in 1.8 ms). Honest measurement via associated path: flood ping 500/500 in 1.1 s = **~450 pps both directions, 0% loss**, fw: +520 tx mpdu / +11 retries, RTT 2.5 ms avg / 1.2 ms min. Headroom over AWDL's ~200-300 fps. Note: hotspot ignores clients without a DHCP lease (static IP => 100% silent) - guest must DHCP for real |
| Date, kernel (`uname -r`), iPhone model/iOS | 2026-12-13, 7.3.6-ogc4.1.fc45.x86_64, iPhone 16 Pro / iOS 27 |
