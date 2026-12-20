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
//! The one exception is the host interface's admin state: the pin's gate refuses the
//! monitor a running interface beside it, so the run takes the interface down and
//! brings it back as found (`Monitor::own`, `Monitor::release`).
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
//!
//! The anchor's AP mode is also what a host's wifi daemon wants to take over:
//! NetworkManager adopts every wifi netdev it does not exclude, and hands it
//! to wpa_supplicant, which stops the anchor's AP and re-types it to station
//! (measured 2026-12-18, on the host with wlo1: ~40 ms after every anchor's
//! birth). The run answers with `Monitor::heal_anchor`: the anchor is checked
//! at creation and on the accounting tick, and put back when re-typed.
//!
//! Measured 2026-12-18, MT7921K, Linux 7.3.9: two unassociated managed
//! interfaces registered independent hardware-ACKed addresses alongside the
//! monitor and AP. Directed vendor actions completed 5/5 for each address;
//! rotating or removing one left the other at 5/5. Monitor rekey alone
//! delivered unicast but completed 0/5: receive delivery is not ACK evidence.
//! The identities are replayed after channel recreation, before traffic resumes.
//! Measured 2026-12-20: an EBUSY recreating the second identity left only the
//! station live. Rollback must replay the pre-retune MACs, not that partial
//! live list, or the guest's still-registered AWDL address disappears.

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
    /// The host's wireless interface: admin-down for the run's duration and
    /// back as found on release, because the pin's gate (own) refuses the
    /// monitor a running interface beside it.
    host_iface: String,
    /// Whether the host interface was up when the run found it: release
    /// brings it back only then.
    host_iface_was_up: bool,
    identities: [Option<(u32, [u8; 6])>; 2],
}

impl Monitor {
    /// Owns the helper's monitor vif: `name`, a monitor on `phy`'s radio, pinned to
    /// `channel`, with the frame socket open. The vif is created here and deleted on
    /// [`Monitor::release`]. A vif of this name that already exists is one a crashed
    /// run of this same helper left behind - it is deleted and re-created fresh (the
    /// recipe above also forbids inheriting a live vif's channel state). One of
    /// another type is refused: the helper destroys no interface but its own.
    ///
    /// The host interface `host_iface` is the one thing beside the helper's vifs the
    /// run touches: it goes administratively down for the run's duration, and comes
    /// back as found on release. The pin below is refused while any other interface
    /// on the phy is running - the kernel's monitor-channel gate
    /// (`cfg80211_can_set_monitor_channel`, measured here 2026-12-18 with the pin
    /// matrix: the host interface up, every channel EBUSY; down, every channel
    /// held) - and mt7921 defines no radios, so there is no per-radio fallback. An
    /// interface up but idle is the state a crashed probe or an earlier run leaves
    /// it in; the run takes it down rather than cascade EBUSY pins, and an
    /// interface NetworkManager has connected never reaches here
    /// ([`check_not_in_use`] refused the start).
    pub fn own(phy: &str, name: &str, channel: u16, host_iface: &str) -> Result<Self> {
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
        // The scan probe is vif-less now, but the connect-based probe it
        // replaced (2026-12-18) could leave its vif behind, and a leftover
        // managed vif spends the phy's interface-combination budget: with
        // wlo1, the anchor and the monitor already at the limit, one leftover
        // managed vif made the probe's own SET_CHANNEL fail EOPNOTSUPP and
        // every later SET_CHANNEL fail EBUSY, and the run's radio never came
        // up. It is ours by name, and none other is touched.
        if let Some(idx) = nl80211::if_index_opt("reimsprobe") {
            let _ = nl.del_interface(idx);
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        // The host interface down for the run (own's doc): after every step
        // above can fail, so a failure here - or any later one, which goes
        // through release() - leaves the interface as it was found.
        let host_iface_was_up = iface_is_up(host_iface);
        if host_iface_was_up {
            nl80211::link_down(host_iface)
                .with_context(|| format!("take {host_iface} admin down for the run"))?;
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
            host_iface: host_iface.to_string(),
            host_iface_was_up,
            identities: [None, None],
        };
        // Always recreate, never skip a same-channel set: a fresh vif lands on the
        // phy's default channel, which is not necessarily the requested one. A failure
        // part way through leaves no vif of ours behind for the next start to find.
        if let Err(e) = me.recreate(channel, [None; 2]) {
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
        let identities = self.identities.map(|entry| entry.map(|(_, mac)| mac));
        retune(before, channel, identities, |target, desired| {
            self.recreate(target, desired)
        })
    }

    fn recreate(&mut self, channel: u16, identities: [Option<[u8; 6]>; 2]) -> Result<()> {
        for slot in (0..2).rev() {
            crate::identity::Backend::remove(self, slot)?;
        }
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
            // The scan stops for 500 ms. With this pause, only ~150 ms
            // remained for receiving beacons on the MT7921.
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        if self.frame_sock >= 0 {
            unsafe { libc::close(self.frame_sock) };
            self.frame_sock = -1;
        }
        self.ifindex = self
            .nl
            .new_interface(self.wiphy, &self.name, IFTYPE_MONITOR)?;
        if let Some(station) = identities[0] {
            nl80211::link_address(&self.name, &station)?;
        }
        nl80211::link_up(&self.name).context("bring the monitor up")?;
        // Above the default 1500 so a full-MTU frame survives its 802.11
        // conversion plus CCMP overhead on the way out (nl80211::link_mtu);
        // 2304 is what hostapd gives its AP interfaces for the same reason.
        nl80211::link_mtu(&self.name, 2304).context("raise the monitor's MTU")?;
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
        exclude_from_network_manager(&self.ap_name, 2)?;
        std::thread::sleep(std::time::Duration::from_millis(250));
        // NM can re-type between NEW_INTERFACE and the exclusion reply.
        nl80211::link_down(&self.ap_name)?;
        self.nl.set_iftype(self.ap, IFTYPE_AP)?;
        nl80211::link_up(&self.ap_name).context("bring the AP anchor up")?;
        let head = beacon_head(&interface_mac(&self.ap_name)?, channel);
        self.nl
            .start_ap(self.ap, chan_to_freq(channel) as u32, &head)
            .context("start the AP anchor")?;
        // The adoption window: a host wifi daemon that adopts the anchor re-types
        // it ~40 ms after its birth (module doc), so the run waits that out and
        // puts the anchor back before handing the radio to the guest. The wait
        // is not optional even in scan-test mode: healing before the flip lands
        // finds the anchor still an AP and does nothing, and the anchor would
        // stay a station for the run's first accounting tick. A failed heal here
        // is a line in the log, not the run's end: the accounting tick (main.rs)
        // checks the anchor the same way every 5 s.
        std::thread::sleep(std::time::Duration::from_millis(250));
        match self.heal_anchor() {
            Ok(true) => println!(
                "anchor was re-typed to station at creation; restored its AP and beacon on channel {channel}"
            ),
            Ok(false) => {}
            Err(e) => eprintln!("anchor heal after creation: {e:#}; the tick will retry"),
        }
        self.frame_sock =
            frame_socket(self.ifindex).with_context(|| format!("frame socket on {}", self.name))?;
        for (slot, identity) in identities.iter().enumerate() {
            if let Some(mac) = identity {
                crate::identity::Backend::add(self, slot, *mac)?;
            }
        }
        Ok(())
    }

    /// Puts the AP anchor back the way `recreate` left it when anything took it
    /// away: an AP vif beaconing on the pinned channel. Returns whether the
    /// anchor was restored.
    ///
    /// What takes it away is a host wifi daemon's adoption of the new netdev
    /// (module doc, measured 2026-12-18): wpa_supplicant stops the anchor's AP
    /// and re-types it to station, and the adopter rewrites the vif's MAC while
    /// it holds it - so the healed beacon head is built from the MAC the vif
    /// has now, not the one at creation. Without the AP the phy holds no
    /// channel of its own and the monitor's injected frames never reach the
    /// air, which is the whole tx path.
    ///
    /// The re-type goes through a down-first window because the card has no
    /// runtime type change (measured 2026-12-18): mt7921's ops carry no
    /// `change_interface`, so mac80211's `ieee80211_runtime_change_iftype`
    /// answers EBUSY for any type change on a *running* vif - a blind
    /// `SET_INTERFACE(AP)` on the live anchor failed exactly so, every tick.
    /// With the vif admin-down the same command takes mac80211's
    /// teardown-and-setup path instead, which needs no driver call and so
    /// succeeds; the adopter's own flip lands the same way, the vif being down
    /// for it too. The MAC survives the change (mac80211's `setup_sdata`
    /// carries `vif.addr` over as-is), so the beacon head reads it after the
    /// re-type, before the AP starts again.
    pub fn heal_anchor(&mut self) -> Result<bool> {
        if self.ap == 0 {
            return Ok(false);
        }
        if self.nl.iftype(self.ap)? == IFTYPE_AP {
            return Ok(false);
        }
        nl80211::link_down(&self.ap_name).context("take the anchor down to re-type it")?;
        self.nl.set_iftype(self.ap, IFTYPE_AP)?;
        nl80211::link_up(&self.ap_name).context("bring the healed anchor up")?;
        let head = beacon_head(&interface_mac(&self.ap_name)?, self.channel);
        self.nl
            .start_ap(self.ap, chan_to_freq(self.channel) as u32, &head)
            .context("restart the AP anchor after a re-type")?;
        Ok(true)
    }

    /// Re-keys the vif's hardware address to `mac`, the guest's registered MAC.
    /// Measured on this radio (2026-12-18): the monitor vif delivered five
    /// broadcast probe requests the board sent and its beacons throughout, and
    /// not one of five unicast probe requests addressed to a MAC the software
    /// filter knew - the drop sits below the helper, at the card's address
    /// filter, which passes unicast only to the vif's own address. A vif that
    /// never carried the guest's MAC is deaf to every unicast the AP answers the
    /// guest with, its auth and assoc replies among them, and every "the AP did
    /// not answer" verdict measured through it is void.
    ///
    /// A live vif may answer EBUSY - mac80211 carries no runtime address change
    /// for a running monitor - so the retry takes the vif admin-down first, the
    /// window [`Self::heal_anchor`] proved on this card.
    pub fn rekey(&mut self, mac: &[u8; 6]) -> Result<()> {
        match nl80211::link_address(&self.name, mac) {
            Ok(()) => Ok(()),
            Err(e) => {
                if !is_ebusy(&e) {
                    return Err(e.context("re-key the monitor vif's address"));
                }
                eprintln!(
                    "{}: the address set is refused while up (EBUSY); retrying admin-down",
                    self.name
                );
                nl80211::link_down(&self.name).context("take the monitor down to re-key it")?;
                let r = nl80211::link_address(&self.name, mac);
                nl80211::link_up(&self.name)
                    .context("bring the monitor back up after the re-key")?;
                r.context("re-key the monitor vif's address (admin-down)")
            }
        }
    }

    /// The helper's vifs a host wifi daemon could adopt: the anchor and every
    /// identity vif that exists. The monitor itself is a monitor interface —
    /// NM does not adopt it as a connectivity device, and it is not excluded.
    pub fn daemon_adoptable_vifs(&self) -> Vec<String> {
        let mut names = Vec::new();
        if self.ap != 0 {
            names.push(self.ap_name.clone());
        }
        for slot in 0..2 {
            if self.identities[slot].is_some() {
                names.push(identity_name(&self.name, slot));
            }
        }
        names
    }

    /// Re-asserts NetworkManager's exclusion of the helper's adoptable vifs.
    /// The runtime exclusion does not survive an NM restart (measured
    /// 2026-12-20: an NM SIGSEGV re-adopted the identity vifs, and the next
    /// retune's registration raced them into EBUSY and ended the run), so
    /// every accounting tick re-asserts it for every vif that exists. A
    /// refusal is a line in the log: the next tick tries again, and a
    /// registration that meets the daemon retries too
    /// ([`crate::identity::Backend::add`]).
    pub fn reassert_nm_exclusion(&self) {
        for name in self.daemon_adoptable_vifs() {
            if let Err(e) = exclude_from_network_manager(&name, 1) {
                eprintln!("NM re-exclusion of {name} failed: {e:#}");
            }
        }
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
    /// helper found it - including the host interface's admin state, up again
    /// when the run took it down. Only ours: an ifindex of 0 is no interface
    /// at all, and none is touched. The restore is best-effort: a failing one
    /// leaves the interface down (the host brings it back with its own
    /// tooling) rather than fail the run's end.
    pub fn release(mut self) {
        for slot in (0..2).rev() {
            let _ = crate::identity::Backend::remove(&mut self, slot);
        }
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
        if self.host_iface_was_up {
            let _ = nl80211::link_up(&self.host_iface);
        }
    }
}

impl crate::identity::Backend for Monitor {
    fn add(&mut self, slot: usize, mac: [u8; 6]) -> Result<()> {
        if slot == 0 {
            self.rekey(&mac)?;
        }
        let name = identity_name(&self.name, slot);
        if nl80211::if_index_opt(&name).is_some() {
            bail!("identity interface {name} already exists");
        }
        let idx = self.nl.new_interface(self.wiphy, &name, 2)?;
        self.identities[slot] = Some((idx, mac));
        // A host wifi daemon's adoption races this registration: the daemon
        // re-types and re-addresses the fresh station vif while it holds it,
        // and the hold window answers EBUSY for the link_up (measured
        // 2026-12-20: an NM restart re-adopted the identity vifs mid-retune,
        // and the vif's link_up failed EBUSY once, ending the run). The
        // exclusion is re-asserted and the whole sequence retried before the
        // identity is refused; a registration that still meets the daemon
        // loses the identity, not the run.
        let result = 'register: {
            for attempt in 1..=3 {
                let r = (|| {
                    exclude_from_network_manager(&name, 2)?;
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    nl80211::link_down(&name)?;
                    self.nl.set_iftype(idx, 2)?;
                    nl80211::link_address(&name, &mac)?;
                    nl80211::link_up(&name)?;
                    if interface_mac(&name)? != mac || self.nl.iftype(idx)? != 2 {
                        bail!("identity changed during registration");
                    }
                    Ok(())
                })();
                match r {
                    Ok(()) => break 'register Ok(()),
                    Err(e) if attempt < 3 => {
                        eprintln!(
                            "{name}: identity registration refused (attempt {attempt}): \
                             {e:#}; re-asserting the exclusion and retrying"
                        );
                        std::thread::sleep(std::time::Duration::from_millis(150));
                    }
                    Err(e) => break 'register Err(e),
                }
            }
            unreachable!()
        };
        if let Err(e) = result {
            self.nl.del_interface(idx)?;
            self.identities[slot] = None;
            return Err(e);
        }
        Ok(())
    }

    fn remove(&mut self, slot: usize) -> Result<()> {
        if let Some((idx, _)) = self.identities[slot] {
            self.nl.del_interface(idx)?;
            self.identities[slot] = None;
        }
        Ok(())
    }
}

fn identity_name(monitor: &str, slot: usize) -> String {
    format!("{}i{slot}", &monitor[..monitor.len().min(13)])
}

/// Only our temporary netdevs are excluded. File capabilities are not needed
/// by nmcli: it uses the logged-in user's NetworkManager D-Bus permission.
/// An installed, running manager that refuses exclusion makes setup fail.
/// `wait_secs` bounds nmcli's wait for the manager: the creation paths give
/// it room to settle; the per-tick re-assertion ([`Monitor::reassert_nm_exclusion`])
/// does not stall the loop on a manager that is restarting.
fn exclude_from_network_manager(name: &str, wait_secs: u8) -> Result<()> {
    use std::process::{Command, Stdio};
    let running = Command::new("nmcli")
        .args(["--wait", "2", "-t", "-f", "RUNNING", "general"])
        .stderr(Stdio::null())
        .output();
    match running {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Ok(out) if out.stdout != b"running\n" => return Ok(()),
        Err(e) => return Err(e.into()),
        _ => {}
    }
    if !Command::new("nmcli")
        .args([
            "--wait",
            &wait_secs.to_string(),
            "device",
            "set",
            name,
            "managed",
            "no",
        ])
        .status()?
        .success()
    {
        bail!("NetworkManager refused to release {name}");
    }
    Ok(())
}

/// Whether any link in `e` carries the kernel's EBUSY: the errno a running vif
/// or a daemon's hold answers for (a re-key, an identity registration, a pin).
fn is_ebusy(e: &anyhow::Error) -> bool {
    e.chain()
        .filter_map(|c| c.downcast_ref::<std::io::Error>())
        .any(|e| e.raw_os_error() == Some(libc::EBUSY))
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if self.frame_sock >= 0 {
            unsafe { libc::close(self.frame_sock) };
        }
    }
}

/// The interface flags sysfs prints, or None when the interface does not
/// exist or the read fails. The file prints with a 0x prefix, which
/// from_str_radix refuses: strip it, or every read fails to 0 and a live
/// interface reads down (measured 2026-12-18: a whole pin matrix run read
/// the host interface down at every checkpoint while an external sampler
/// saw it up the entire time).
fn read_iface_flags(name: &str) -> Option<u64> {
    std::fs::read_to_string(format!("/sys/class/net/{name}/flags"))
        .ok()
        .and_then(|s| u64::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
}

/// Whether `name` is administratively up (IFF_UP): the state the kernel
/// counts as a running interface, and so as beside the monitor at a pin
/// (`Monitor::own`). A missing interface is not up.
fn iface_is_up(name: &str) -> bool {
    read_iface_flags(name).is_some_and(|f| f & 1 != 0)
}

/// Bench-only [bench]: the pin matrix, standalone. `REIMS_WIFI_STA_TEST` runs
/// it before the helper owns any vif, and the run ends there - no VM is
/// served, so the probe cannot contaminate a live run's radio.
///
/// What it decides. The helper's pins in the failed VM run (measured
/// 2026-12-18) held once - the startup pin, channel 149 - and EBUSY'd every
/// pin after, channel 6 and the return alike; the earlier three-phase probe
/// (same day) EBUSY'd every pin while never bringing its monitor vif up,
/// which exonerated the scan, the host interface's state, and vif churn.
/// The kernel's gate is `cfg80211_can_set_monitor_channel` (read from the
/// net/wireless source, not measured on this kernel): SET_CHANNEL on a
/// monitor passes only if (1) a monitor vif is *running* -
/// `num_running_monitor_ifaces` counts a monitor only from its NETDEV_UP
/// (net/wireless/core.c) - and (2) no other *running* interface shares the
/// phy: if all running interfaces are monitors (`cfg80211_has_monitors_only`),
/// the pin goes to the driver; otherwise the wiphy's radio index decides,
/// and mt7921 defines no radios (its driver sets no `n_radio`), so the index
/// lookup fails and the pin is refused EBUSY - on every channel. The
/// channel was never the variable; what ran beside the monitor was.
///
/// Six cells on one freshly loaded driver, each a fresh monitor vif pinned,
/// reported and deleted on every path (a leaked vif spends the phy's
/// interface budget - measured the same day):
/// - cells 1-2: the monitor never brought up, channel 6 then 149 - check 1
///   alone, the earlier probe's operation reproduced;
/// - cells 3-4: the monitor up, the host interface admin down - the state
///   the helper's one held pin ran in, held here across the run;
/// - cells 5-6: the monitor up, the host interface pulsed up - the state
///   the toggling mystery leaves it in.
///
/// Which cells hold says which check the run's pins hit. The host interface
/// is only read and pulsed: never deleted, re-typed, or associated with
/// anything.
pub fn pin_matrix_probe(phy: &str, host_iface: &str) -> Result<()> {
    let mut nl = nl80211::Nl80211::open()?;
    let wiphy = nl80211::wiphy_index(phy).with_context(|| format!("the phy {phy}"))?;

    // Admin state off the interface flags' IFF_UP bit: operstate reads
    // "down" for an unassociated interface even while it is up, so it is
    // reported, not tested (measured 2026-12-18: wlo1 came back admin DOWN
    // from a driver reload).
    let flags = || read_iface_flags(host_iface).unwrap_or(0);
    // Pulses the host interface to the state a block of cells needs. Its
    // toggling (something pulsed wlo1 up between reads on 2026-12-18) is
    // watched for across the run by the per-block reports, not assumed.
    let admin = |up: bool| -> Result<()> {
        if flags() & 1 != u64::from(up) {
            if up {
                nl80211::link_up(host_iface).with_context(|| format!("bring {host_iface} up"))?;
            } else {
                nl80211::link_down(host_iface)
                    .with_context(|| format!("take {host_iface} down"))?;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        Ok(())
    };
    println!(
        "pin matrix: {host_iface} starts admin {} (IFF_UP)",
        if flags() & 1 != 0 { "up" } else { "down" }
    );

    // One cell: a leftover probe vif of an earlier cell or a crashed probe
    // goes, a fresh monitor vif is made, brought up if the cell says so,
    // pinned to the cell's channel, reported, and deleted on every path.
    fn pin_cell(
        nl: &mut nl80211::Nl80211,
        wiphy: u32,
        cell: &str,
        channel: u16,
        monitor_up: bool,
    ) -> bool {
        const PROBE_VIF: &str = "reimsprobe";
        if let Some(old) = nl80211::if_index_opt(PROBE_VIF) {
            let _ = nl.del_interface(old);
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let freq = chan_to_freq(channel);
        let ok = match nl.new_interface(wiphy, PROBE_VIF, nl80211::IFTYPE_MONITOR) {
            Ok(probe_idx) => {
                let up_ok = if monitor_up {
                    match nl80211::link_up(PROBE_VIF) {
                        Ok(()) => true,
                        Err(e) => {
                            println!(
                                "pin matrix: {cell}: {PROBE_VIF} could not be brought up ({e:#})"
                            );
                            false
                        }
                    }
                } else {
                    true
                };
                if !up_ok {
                    false
                } else {
                    match nl.set_channel_freq(wiphy, probe_idx, freq as u32) {
                        Ok(()) => {
                            println!(
                                "pin matrix: {cell}: {PROBE_VIF} pinned to channel {channel} ({freq} MHz)"
                            );
                            true
                        }
                        Err(e) => {
                            println!("pin matrix: {cell}: {PROBE_VIF} SET_CHANNEL failed ({e:#})");
                            false
                        }
                    }
                }
            }
            Err(e) => {
                println!("pin matrix: {cell}: no monitor vif could be made ({e:#})");
                false
            }
        };
        if let Some(idx) = nl80211::if_index_opt(PROBE_VIF)
            && let Err(e) = nl.del_interface(idx)
        {
            println!(
                "pin matrix: {PROBE_VIF} could not be deleted ({e:#}); \
                     a leftover vif spends the phy's interface budget"
            );
        }
        ok
    }

    // Cells 1-2: the check-1 baseline - the monitor is never brought up, so
    // `num_running_monitor_ifaces` is zero whatever the host interface does.
    // The earlier three-phase probe ran exactly this operation on every
    // phase, and EBUSY'd every time.
    let c1 = pin_cell(&mut nl, wiphy, "cell 1 (monitor down, ch6)", 6, false);
    let c2 = pin_cell(&mut nl, wiphy, "cell 2 (monitor down, ch149)", 149, false);
    println!(
        "pin matrix: {host_iface} admin {} after cells 1-2",
        if flags() & 1 != 0 { "up" } else { "down" }
    );

    // Cells 3-4: the host interface admin down - the reload leaves it so,
    // and admin() holds it there: the state the helper's one held pin ran
    // in, with recreate()'s anchor teardown out of the way the same way.
    admin(false)?;
    let c3 = pin_cell(
        &mut nl,
        wiphy,
        "cell 3 (monitor up, host iface down, ch6)",
        6,
        true,
    );
    let c4 = pin_cell(
        &mut nl,
        wiphy,
        "cell 4 (monitor up, host iface down, ch149)",
        149,
        true,
    );
    println!(
        "pin matrix: {host_iface} admin {} after cells 3-4",
        if flags() & 1 != 0 { "up" } else { "down" }
    );

    // Cells 5-6: the host interface pulsed up - the state the toggling
    // leaves it in, and the state a connected host Wi-Fi session would. It
    // stays up afterwards: unmanaged and unassociated, it does real work
    // for no one.
    admin(true)?;
    let c5 = pin_cell(
        &mut nl,
        wiphy,
        "cell 5 (monitor up, host iface up, ch6)",
        6,
        true,
    );
    let c6 = pin_cell(
        &mut nl,
        wiphy,
        "cell 6 (monitor up, host iface up, ch149)",
        149,
        true,
    );

    let v = |held: bool| if held { "held" } else { "failed" };
    println!(
        "pin matrix: verdict: cell 1 {}, cell 2 {}, cell 3 {}, cell 4 {}, cell 5 {}, cell 6 {}",
        v(c1),
        v(c2),
        v(c3),
        v(c4),
        v(c5),
        v(c6),
    );
    println!(
        "pin matrix: {host_iface} ends admin {} (IFF_UP)",
        if flags() & 1 != 0 { "up" } else { "down" }
    );
    Ok(())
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

/// A failed recreation can leave only some identities live. Both attempts
/// receive the original desired MACs, even for a same-channel recovery.
fn retune(
    before: u16,
    channel: u16,
    identities: [Option<[u8; 6]>; 2],
    mut recreate: impl FnMut(u16, [Option<[u8; 6]>; 2]) -> Result<()>,
) -> Result<()> {
    let Err(e) = recreate(channel, identities) else {
        return Ok(());
    };
    if before != 0 {
        recreate(before, identities).with_context(|| {
            format!("move to channel {channel} failed ({e:#}), and so did the return to {before}")
        })?;
        return Err(e.context(format!("stayed on channel {before}")));
    }
    Err(e)
}

#[cfg(test)]
mod channel_tests {
    use super::*;

    #[test]
    fn failed_retune_restores_both_identities_from_before_the_teardown() {
        let desired = [Some([2, 1, 2, 3, 4, 5]), Some([2, 1, 2, 3, 4, 6])];
        for failed_slot in 0..2 {
            for target in [44, 149] {
                let mut live = desired;
                let mut calls = Vec::new();
                let error = retune(149, target, desired, |channel, identities| {
                    calls.push((channel, identities));
                    live = [None; 2];
                    for slot in 0..2 {
                        if calls.len() == 1 && slot == failed_slot {
                            bail!("injected identity {slot} EBUSY");
                        }
                        live[slot] = identities[slot];
                    }
                    Ok(())
                })
                .unwrap_err();
                assert_eq!(calls, vec![(target, desired), (149, desired)]);
                assert_eq!(live, desired);
                assert!(error.to_string().contains("stayed on channel 149"));
            }
        }
    }

    #[test]
    fn successful_retune_replays_disabled_and_enabled_identity_slots() {
        for desired in [
            [None, None],
            [Some([2, 1, 2, 3, 4, 5]), None],
            [None, Some([2, 1, 2, 3, 4, 6])],
        ] {
            let mut calls = Vec::new();
            retune(149, 44, desired, |channel, identities| {
                calls.push((channel, identities));
                Ok(())
            })
            .unwrap();
            assert_eq!(calls, vec![(44, desired)]);
        }
    }

    #[test]
    fn failed_return_is_reported_and_initial_setup_has_no_return_channel() {
        let mut calls = Vec::new();
        let error = retune(149, 44, [None; 2], |channel, _| {
            calls.push(channel);
            bail!("injected");
        })
        .unwrap_err();
        assert_eq!(calls, vec![44, 149]);
        assert!(error.to_string().contains("and so did the return to 149"));

        calls.clear();
        assert!(
            retune(0, 149, [None; 2], |channel, _| {
                calls.push(channel);
                bail!("injected");
            })
            .is_err()
        );
        assert_eq!(calls, vec![149]);
    }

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
