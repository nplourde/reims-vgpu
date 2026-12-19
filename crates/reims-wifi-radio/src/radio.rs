//! Radio ownership: the helper's own monitor vif and the AF_PACKET frame path.
//!
//! The life cycle is exactly what the spikes measured (2026-12-13, kernel 7.3.6,
//! MT7921): a channel change on a live monitor vif leaves the radio receiving nothing,
//! `ip link` down/up does not heal it, and `iw set channel` while down is rejected EBUSY.
//! The only working recipe is **delete the vif, re-add it, set the channel while up**,
//! so `set_channel` re-creates the interface every time (~0.2 s, and the reason the
//! guest's channel changes must be rare, which AWDL's design already wants).
//!
//! The vif is the helper's own, named for the VM (`reims<vm>mon`, main.rs): the host's
//! managed interface keeps its name, its type and its association and is never deleted
//! or re-typed - the card stays the host's. A vif of the helper's name that outlives a
//! crashed run is the helper's to reclaim: it deletes and re-creates it, replaying its
//! own start-up over its own remains. Any other interface is refused, never touched.
//!
//! The frame path is AF_PACKET `SOCK_RAW` on the monitor interface, which is how the
//! spikes injected and captured: TX frames get a 16-byte radiotap header (present =
//! rates + channel; rate 6 Mb/s; the driver rewrites the rate itself anyway, and
//! channel flags are 0 because Linux keys off the frequency). mac80211 locates the
//! 802.11 header at exactly `it_len` bytes in (`ieee80211_monitor_start_xmit`), so
//! the declared length must equal the real one: a shorter one injects whatever bytes
//! sit at that offset instead of the guest's frame. RX drops the radiotap header the
//! kernel prepends, whatever its length field says.
//!
//! TX needs an anchor: the MT7921 schedules no transmit on a channel it does
//! not hold (measured: 14k injected frames, tx_packets stayed 0), so the pair
//! includes a third vif, an AP named `reimsap<vm-tail>` beaconing on the
//! pinned channel - see `Monitor::ap`. iw refuses to create AP vifs without a
//! management daemon; that refusal is iw's own, the phy lists AP in its
//! supported modes and the kernel takes the vif over netlink.

use crate::nl80211::{self, IFTYPE_AP, IFTYPE_MONITOR};
use anyhow::{Context, Result, bail};
use std::os::unix::io::RawFd;

/// The monitor interface: recreated on every channel change, per the recipe above.
pub struct Monitor {
    nl: nl80211::Nl80211,
    wiphy: u32,
    name: String,
    channel: u16,
    frame_sock: RawFd,
    ifindex: u32,
    /// The AP anchor's ifindex: a vif nobody joins, beaconing on the pinned
    /// channel. The MT7921 puts no frame on the air - monitor-injected among
    /// them - unless the phy already holds that channel; measured on this
    /// radio: 14k injected frames left the process with tx_packets staying 0
    /// while the radio held no channel of its own. The anchor is what holds
    /// it. iw refuses to create AP vifs without hostapd, but that refusal is
    /// iw's: the phy lists AP among its supported interface modes, and the
    /// kernel takes the vif over netlink.
    ap: u32,
    ap_name: String,
}

impl Monitor {
    /// Owns the helper's monitor vif: `name`, a monitor on `phy`'s radio, pinned to
    /// `channel`, with the frame socket open. The vif is created here and deleted on
    /// [`Monitor::release`]; nothing else on the phy is touched. A vif of this name
    /// that already exists is one a crashed run of this same helper left behind - it
    /// is deleted and re-created fresh (the recipe above also forbids inheriting a
    /// live vif's channel state). One of another type is refused: the helper destroys
    /// no interface but its own.
    pub fn own(phy: &str, name: &str, channel: u16) -> Result<Self> {
        let mut nl = nl80211::Nl80211::open()?;
        let wiphy = nl80211::wiphy_index(phy)?;
        if let Some(idx) = nl80211::if_index_opt(name) {
            if !is_monitor(name) {
                bail!(
                    "{name} exists but is not a monitor interface; the helper only \
                       owns monitor vifs, delete it first"
                );
            }
            nl.del_interface(idx)
                .context("delete the helper's leftover monitor vif")?;
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        // A leftover anchor of a crashed run goes the same way: ours by name,
        // and none other is touched.
        if let Some(idx) = nl80211::if_index_opt(&ap_vif_name(name)) {
            let _ = nl.stop_ap(idx);
            let _ = nl.del_interface(idx);
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let mut me = Self {
            nl,
            wiphy,
            name: name.to_string(),
            channel: 0,
            frame_sock: -1,
            ifindex: 0,
            ap: 0,
            ap_name: ap_vif_name(name),
        };
        // Always recreate, never skip a same-channel set: a fresh vif lands on the
        // phy's default channel, which is not necessarily the requested one. A failure
        // part way through leaves no vif of ours behind for the next start to find.
        if let Err(e) = me.recreate(channel) {
            me.release();
            return Err(e);
        }
        Ok(me)
    }

    /// Re-creates the monitor vif pinned to `channel`, the only recipe that is not deaf
    /// after the first change (module doc). A same-channel set still recreates: cheap,
    /// and it heals a radio that went deaf for a reason we have not seen yet.
    ///
    /// The old vif is gone before the new one is made, so a failure part way would leave
    /// the guest with no radio at all: it goes back to the channel it was on, and the
    /// error says the move did not happen. [`Self::channel`] is always where the radio is.
    pub fn set_channel(&mut self, channel: u16) -> Result<()> {
        let before = self.channel;
        let Err(e) = self.recreate(channel) else {
            return Ok(());
        };
        if before != 0 && before != channel {
            self.recreate(before).with_context(|| {
                format!(
                    "move to channel {channel} failed ({e:#}), and so did the return to {before}"
                )
            })?;
            return Err(e.context(format!("stayed on channel {before}")));
        }
        Err(e)
    }

    fn recreate(&mut self, channel: u16) -> Result<()> {
        // The anchor goes before the monitor: while it beacons it holds the
        // channel, and mac80211 refuses the monitor's retune (EBUSY) under
        // that claim, so a channel change is a full teardown of the pair.
        if self.ap != 0 {
            let _ = self.nl.stop_ap(self.ap);
            let _ = self.nl.del_interface(self.ap);
            self.ap = 0;
        }
        if self.ifindex != 0 {
            let _ = self.nl.del_interface(self.ifindex);
            self.ifindex = 0;
            self.channel = 0;
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        if self.frame_sock >= 0 {
            unsafe { libc::close(self.frame_sock) };
            self.frame_sock = -1;
        }
        self.ifindex = self
            .nl
            .new_interface(self.wiphy, &self.name, IFTYPE_MONITOR)?;
        nl80211::link_up(&self.name).context("bring the monitor up")?;
        self.nl
            .set_channel_freq(self.wiphy, self.ifindex, chan_to_freq(channel) as u32)
            .with_context(|| format!("pin {} to channel {channel}", self.name))?;
        self.channel = channel;
        // The anchor, on the same phy and the same channel, started only after
        // the monitor holds it (the EBUSY above; AP and monitor share one
        // channel context). It beacons an open network named reimsa that
        // answers no association - there so the firmware has a channel to
        // transmit on at all.
        self.ap = self
            .nl
            .new_interface(self.wiphy, &self.ap_name, IFTYPE_AP)?;
        nl80211::link_up(&self.ap_name).context("bring the AP anchor up")?;
        let head = beacon_head(&interface_mac(&self.ap_name)?, channel);
        self.nl
            .start_ap(self.ap, chan_to_freq(channel) as u32, &head)
            .context("start the AP anchor")?;
        self.frame_sock =
            frame_socket(self.ifindex).with_context(|| format!("frame socket on {}", self.name))?;
        Ok(())
    }

    /// The channel pinned right now, for stats.
    pub fn channel(&self) -> u16 {
        self.channel
    }

    /// The frame socket fd, for the main poll loop.
    pub fn fd(&self) -> RawFd {
        self.frame_sock
    }

    /// One frame from the radio: a datagram with its radiotap header stripped. Runt or
    /// bogus datagrams are skipped, never fatal.
    pub fn recv<'a>(&self, buf: &'a mut [u8]) -> Result<Option<&'a mut [u8]>> {
        let n = unsafe {
            libc::recv(
                self.frame_sock,
                buf.as_mut_ptr().cast(),
                buf.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            // The drain loop in main polls then reads until the socket runs dry; EAGAIN
            // and ENETDOWN both mean "nothing more right now", not an error.
            if e.raw_os_error() == Some(libc::EAGAIN) || e.raw_os_error() == Some(libc::ENETDOWN) {
                return Ok(None);
            }
            return Err(e).context("recv(monitor)");
        }
        let n = n as usize;
        if n < 8 || buf[0] != 0 {
            return Ok(None); // shorter than any radiotap header, or not radiotap
        }
        let hdr = u16::from_le_bytes([buf[2], buf[3]]) as usize;
        if hdr < 8 || hdr > n {
            return Ok(None);
        }
        Ok(Some(&mut buf[hdr..n]))
    }

    /// One frame to the radio: the guest's plain 802.11 frame with our radiotap
    /// header, written to the monitor vif. The AP anchor holds the channel the
    /// firmware needs before it schedules any transmit; without it the frames
    /// left the process and never reached the air (measured: tx_packets stayed
    /// 0). A failed submit is an error the caller counts, never a parked thread.
    pub fn send(&self, body: &[u8]) -> Result<()> {
        let mut msg = tx_radiotap(chan_to_freq(self.channel));
        msg.extend_from_slice(body);
        let sa = sockaddr_ll(self.ifindex);
        let rc = unsafe {
            libc::sendto(
                self.frame_sock,
                msg.as_ptr().cast(),
                msg.len(),
                0,
                std::ptr::addr_of!(sa).cast::<libc::sockaddr>(),
                std::mem::size_of::<libc::sockaddr_ll>() as u32,
            )
        };
        if rc < 0 {
            return Err(std::io::Error::last_os_error()).context("sendto(monitor)");
        }
        Ok(())
    }

    /// Stops the anchor and deletes the helper's vifs, leaving the host as the
    /// helper found it. Only ours: an ifindex of 0 is no interface at all, and
    /// none is touched.
    pub fn release(mut self) {
        if self.ap != 0 {
            let _ = self.nl.stop_ap(self.ap);
            let _ = self.nl.del_interface(self.ap);
            self.ap = 0;
        }
        if self.ifindex != 0 {
            let _ = self.nl.del_interface(self.ifindex);
            self.ifindex = 0;
            self.channel = 0;
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if self.frame_sock >= 0 {
            unsafe { libc::close(self.frame_sock) };
        }
    }
}

/// The AP anchor's name: the monitor's `reimsta` prefix swapped for `reimsap`,
/// so the vifs of one VM read as a set and the name stays within IFNAMSIZ
/// (appending a suffix to the monitor's name does not: 16 bytes is an EINVAL
/// from the kernel, measured). A name the helper was not given its standard
/// form is carried over in its alphanumeric tail.
fn ap_vif_name(monitor: &str) -> String {
    match monitor.strip_prefix("reimsta") {
        Some(tail) => format!("reimsap{}", &tail[..tail.len().min(8)]),
        None => {
            let mut s = String::from("reimsap");
            s.extend(
                monitor
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .take(8),
            );
            s
        }
    }
}

/// The anchor's beacon head: everything a beacon carries before the TIM,
/// which mac80211 appends from the DTIM period. The header's duration and
/// sequence and the timestamp are rewritten per beacon; what matters is that
/// the head parses (cfg80211 reads the SSID out of it) and reads as an ordinary
/// open 20 MHz network on the anchored channel with the rates every client has.
fn beacon_head(bssid: &[u8; 6], channel: u16) -> Vec<u8> {
    let mut h = Vec::with_capacity(64);
    h.extend_from_slice(&[0x80, 0x00]); // beacon, no flags
    h.extend_from_slice(&[0x00, 0x00]); // duration: the driver fills it
    h.extend_from_slice(&[0xff; 6]); // broadcast RA
    h.extend_from_slice(bssid); // TA
    h.extend_from_slice(bssid); // BSSID
    h.extend_from_slice(&[0x00, 0x00]); // sequence: mac80211 fills it
    h.extend_from_slice(&[0u8; 8]); // timestamp: mac80211 fills it
    h.extend_from_slice(&100u16.to_le_bytes()); // beacon interval, TU
    h.extend_from_slice(&0x0001u16.to_le_bytes()); // capability: ESS, open
    h.extend_from_slice(&[0x00, 0x06, b'r', b'e', b'i', b'm', b's', b'a']); // SSID
    h.extend_from_slice(&[0x01, 0x08, 0x82, 0x84, 0x8b, 0x96, 0x24, 0x30, 0x48, 0x6c]); // supported rates
    h.extend_from_slice(&[0x03, 0x01, channel as u8]); // DS parameter
    h
}

/// A netdev's MAC as sysfs writes it.
fn interface_mac(name: &str) -> Result<[u8; 6]> {
    let s = std::fs::read_to_string(format!("/sys/class/net/{name}/address"))
        .with_context(|| format!("mac of {name}"))?;
    let mut mac = [0u8; 6];
    for (i, part) in s.trim().split(':').take(6).enumerate() {
        mac[i] = u8::from_str_radix(part, 16).with_context(|| format!("mac of {name}: {s:?}"))?;
    }
    Ok(mac)
}

/// Whether `name` is currently a monitor interface: sysfs type 803 is ARPHRD_IEEE80211
/// plus radiotap.
fn is_monitor(name: &str) -> bool {
    std::fs::read_to_string(format!("/sys/class/net/{name}/type"))
        .map(|t| t.trim() == "803")
        .unwrap_or(false)
}

/// AF_PACKET raw on the monitor interface, bound to all protocols, as tcpdump and
/// wlinject use it.
fn frame_socket(ifindex: u32) -> Result<RawFd> {
    let fd = unsafe {
        libc::socket(
            libc::AF_PACKET,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            3u16.to_be() as i32, // ETH_P_ALL, network order
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("socket(AF_PACKET)");
    }
    let sa = sockaddr_ll(ifindex);
    let rc = unsafe {
        libc::bind(
            fd,
            std::ptr::addr_of!(sa).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_ll>() as u32,
        )
    };
    if rc < 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e).context("bind(AF_PACKET)");
    }
    // O_NONBLOCK so a full qdisc queue returns EAGAIN from sendto instead of parking
    // the whole poll loop; drops are counted, stalls are not.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    Ok(fd)
}

fn sockaddr_ll(ifindex: u32) -> libc::sockaddr_ll {
    let mut sa: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
    sa.sll_family = libc::AF_PACKET as u16;
    sa.sll_protocol = 3u16.to_be(); // ETH_P_ALL
    sa.sll_ifindex = ifindex as i32;
    sa
}

/// The radiotap header every injected frame carries: present = rate + channel,
/// rate 6 Mb/s (the rate field counts half-Mb/s units), the channel's frequency
/// with flags 0. `it_len` equals the real length because mac80211 locates the
/// 802.11 header at exactly that offset; a shorter one injects the wrong bytes.
fn tx_radiotap(freq_mhz: u16) -> Vec<u8> {
    let mut msg = Vec::with_capacity(16);
    // radiotap: it_version, it_pad, it_len(16), it_present = rates | channel.
    msg.extend_from_slice(&[0, 0, 16, 0, 0x0c, 0, 0, 0]);
    msg.push(0x0c); // rate: 6 Mb/s; the field counts half-Mb/s units.
    msg.push(0); // pad: the channel field aligns to 2 bytes from the header start.
    // The channel field is a u32 frequency plus a u16 flags word; Linux keys
    // off the frequency and leaves the flags 0.
    msg.extend_from_slice(&(freq_mhz as u32).to_le_bytes());
    msg.extend_from_slice(&0u16.to_le_bytes());
    msg
}

/// Channel to frequency in MHz: 2.4 GHz 1-14 and the 5 GHz band, which is all the CA
/// allow-list uses.
pub fn chan_to_freq(channel: u16) -> u16 {
    match channel {
        1..=13 => 2407 + channel * 5,
        14 => 2484,
        32..=177 => 5000 + channel * 5,
        _ => 5745, // channel 149, the plan's fallback
    }
}

/// The Wi-Fi Direct social channels - where AWDL and AirDrop discover and
/// negotiate peers - every one of them legal without DFS in Canada (`iw reg
/// get`: 2400-2483, U-NII-1 5150-5250, U-NII-3 5730-5850). The spike's three
/// (6, 44, 149) left a peer that searched on 1, 11, 153 or 161 unheard; DFS
/// channels stay out - injecting there wants CAC the helper has no business
/// doing.
pub const TX_CHANNELS: [u16; 11] = [1, 6, 11, 36, 40, 44, 48, 149, 153, 157, 161];

/// The channels the helper will transmit on: it refuses others rather than
/// trusting a guest to stay legal.
pub fn tx_allowed(channel: u16) -> bool {
    TX_CHANNELS.contains(&channel)
}

/// Refuses to take the device over while NetworkManager has it connected (the plan),
/// naming the command that fixes it.
pub fn check_not_in_use(ifname: &str) -> Result<()> {
    let out = std::process::Command::new("nmcli")
        .args(["-t", "-f", "DEVICE,STATE", "device", "status"])
        .output();
    let Ok(out) = out else {
        return Ok(()); // no nmcli on PATH: nothing to refuse, the caller's host, their word
    };
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some((dev, state)) = line.split_once(':')
            && dev == ifname
            && in_use(state)
        {
            bail!(
                "{ifname} is {state} through NetworkManager, and this card has one radio: \
                 the guest's channel would pull the host's own Wi-Fi off its network. \
                 Disconnect the host's Wi-Fi (the host on a wired link) to give the guest the air"
            );
        }
    }
    Ok(())
}

/// Whether a NetworkManager device state is the host using its Wi-Fi: connected in any
/// flavour (`connected`, `connected (externally)`, `connected (site only)`), or on its
/// way there (`connecting (…)`).
fn in_use(state: &str) -> bool {
    state.starts_with("connected") || state.starts_with("connecting")
}

#[cfg(test)]
mod channel_tests {
    #[test]
    fn frequency_follows_the_channel() {
        assert_eq!(super::chan_to_freq(149), 5745);
        assert_eq!(super::chan_to_freq(6), 2437);
        assert_eq!(super::chan_to_freq(44), 5220);
    }

    /// IFNAMSIZ is 16 bytes with the NUL: a 16-character name is EINVAL. The
    /// anchor's name is derived to stay under it for any monitor name of the set.
    #[test]
    fn ap_anchor_names_fit_ifnamesiz() {
        assert_eq!(super::ap_vif_name("reimstaho5e6a0e"), "reimsapho5e6a0e");
        assert_eq!(super::ap_vif_name("weird-name-1"), "reimsapweirdnam");
        for n in ["a", &"b".repeat(30)] {
            assert!(super::ap_vif_name(n).len() <= 15, "name too long: {n}");
        }
    }
}

#[cfg(test)]
mod nm_tests {
    #[test]
    fn every_connected_state_is_in_use() {
        for st in [
            "connected",
            "connected (externally)",
            "connected (site only)",
            "connecting (getting IP configuration)",
        ] {
            assert!(super::in_use(st), "{st}");
        }
        for st in ["disconnected", "unavailable", "unmanaged", "deactivating"] {
            assert!(!super::in_use(st), "{st}");
        }
    }
}
