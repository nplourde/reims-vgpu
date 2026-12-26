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
//! Measured 2026-12-26 (plan radio-continuity-revalidation, step 1): under a
//! host NM managing the phy, every fresh identity vif is adopted within ~20 ms
//! of its creation and wpa_supplicant contends on it; the contention
//! outlasts a ~1.5 s registration budget (125 of 130 guest requests refused
//! at link_up, EBUSY, though every exclusion answered Ok). The registration's
//! retry budget and its NM-release wait ([`register_with_retries`],
//! [`wait_nm_release`]) are sized to that measurement.
//!
//! The MACs a retune replays are the caller's confirmed set, never this
//! monitor's live list: a failed move tears the live list down partway, and
//! a retry that snapshot it returns success with a slot the guest still
//! holds registered missing. A move whose rollback also fails leaves the
//! radio unverified - traffic stays suspended while one bounded recovery
//! attempt runs on the requested channel, and the radio verifies (frame
//! socket, TX anchor, both identity slots read back from the kernel) before
//! traffic resumes. A recovery that fails ends the run rather than resume
//! half-restored: QEMU sees the radio loss, not a silent identity loss.

use crate::nl80211::{self, IFTYPE_AP, IFTYPE_MONITOR};
use anyhow::{Context, Result, bail};
use std::os::unix::io::RawFd;

/// Where a retune attempt actually left the radio. The caller's policy
/// follows the variant (main.rs): [`Retune::Moved`] publishes the channel,
/// [`Retune::RolledBack`] keeps the normal retry, and
/// [`Retune::Unverified`] suspends traffic until one bounded recovery
/// verifies the radio or the run ends.
#[derive(Debug)]
pub enum Retune {
    /// The move succeeded: the radio is on the requested channel with the
    /// confirmed identities, verified by construction - the rebuild
    /// replays every slot of `confirmed` before it returns.
    Moved,
    /// The move failed and the return to the old channel verified: the
    /// radio is on the channel it held before, with the confirmed
    /// identities. The error is the move's, saying the stay.
    RolledBack(anyhow::Error),
    /// The move failed and so did the return: nothing about the radio is
    /// verified. The error chains both failures. The caller must not
    /// forward traffic or answer identity requests until
    /// [`Monitor::recover`] verifies the radio or the run ends. (The
    /// sub-case of a failed move with no channel to return to - a
    /// monitor that never held one - is unreachable in the poll loop:
    /// [`Monitor::own`] pins the first channel or fails the run there.)
    Unverified(anyhow::Error),
}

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
    /// the guest with no radio at all: the move returns [`Retune::RolledBack`] or
    /// [`Retune::Unverified`] saying where the radio actually is, and the caller's
    /// policy follows it. The MACs replayed are `confirmed`, the caller's last
    /// confirmed identities - never this monitor's live list, which a failed move
    /// tears down partway (module doc); the same snapshot drives the move, the
    /// return and [`Self::recover`]. [`Self::channel`] is always where the radio
    /// is, whatever the outcome.
    pub fn set_channel(&mut self, channel: u16, confirmed: [Option<[u8; 6]>; 2]) -> Retune {
        let before = self.channel;
        retune(before, channel, confirmed, |target, desired| {
            self.recreate(target, desired)
        })
    }

    /// One bounded recovery attempt on `channel` after a retune whose move and
    /// return both failed ([`Retune::Unverified`]): the vif pair is rebuilt on
    /// the requested channel with `confirmed`, and the radio is then verified
    /// against the invariant (module doc) before the caller resumes traffic.
    /// The attempt is bounded to one - a failure here ends the run through
    /// normal cleanup, so QEMU sees the radio lost rather than the helper
    /// resuming from a half-restored radio.
    pub fn recover(&mut self, channel: u16, confirmed: [Option<[u8; 6]>; 2]) -> Result<()> {
        self.recreate(channel, confirmed)?;
        self.verify(channel, confirmed)
    }

    /// Verifies the radio against the invariant: a usable frame socket, the TX
    /// anchor an AP on the reported channel, and both identity slots matching
    /// `confirmed`, disabled slots included. An anchor re-typed by a host wifi
    /// daemon is put back first ([`Self::heal_anchor`]); a heal that fails here
    /// is an error, not the tick's loggable line, because the radio is about
    /// to be declared recovered.
    fn verify(&mut self, channel: u16, confirmed: [Option<[u8; 6]>; 2]) -> Result<()> {
        if self.frame_sock < 0 {
            bail!("the frame socket is not open");
        }
        if self.channel != channel {
            bail!(
                "the radio is on channel {}, not the requested {channel}",
                self.channel
            );
        }
        if self.ap == 0 {
            bail!("the TX anchor is gone");
        }
        self.heal_anchor()?;
        let live = self.identities.map(|entry| entry.map(|(_, mac)| mac));
        if live != confirmed {
            bail!("the live identities {live:?} do not match the confirmed set {confirmed:?}");
        }
        Ok(())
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
        // NM can adopt and re-type the anchor between NEW_INTERFACE and the
        // exclusion reply (module doc): wait out its release of the vif -
        // the same gate the identity registration runs - then take the vif
        // down and re-type it before bringing it up.
        if exclude_from_network_manager(&self.ap_name, 2)? {
            wait_nm_release(
                &self.ap_name,
                std::time::Duration::from_millis(NM_RELEASE_WAIT_MS),
            );
        }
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
        let sa = sockaddr_ll(self.ifindex, tx_protocol(body));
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
        // and the vif's link_up failed EBUSY once, ending the run). Measured
        // 2026-12-26 (plan radio-continuity-revalidation, step 1): under a
        // host NM actively managing the phy the collision is not transient -
        // every fresh identity vif is adopted within ~20 ms of its creation,
        // wpa_supplicant contends on it, and the contention outlasts the
        // previous ~1.5 s budget: 125 of 130 guest requests were refused at
        // link_up though every exclusion answered Ok, and the wins spread
        // across minutes (Run A: 7 of 206) show the window is finite. The
        // exclusion is re-asserted and the whole sequence retried per
        // [`IDENTITY_BACKOFF_MS`] before the identity is refused; a
        // registration that still meets the daemon loses the identity, not
        // the run.
        let result = register_with_retries(&name, &IDENTITY_BACKOFF_MS, |_| {
            // Wait out the daemon's hold before operating on the vif:
            // the blind 250 ms sleep this replaced guessed at the
            // adoption cycle's length; the wait reads NM's own device
            // table (see its doc).
            if exclude_from_network_manager(&name, 2)? {
                wait_nm_release(&name, std::time::Duration::from_millis(NM_RELEASE_WAIT_MS));
            }
            nl80211::link_down(&name)?;
            self.nl.set_iftype(idx, 2)?;
            nl80211::link_address(&name, &mac)?;
            nl80211::link_up(&name)?;
            if interface_mac(&name)? != mac || self.nl.iftype(idx)? != 2 {
                bail!("identity changed during registration");
            }
            Ok(())
        });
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

/// The identity registration retry budget: five attempts, and the waits
/// between them growing from 250 ms to 1 s. Measured 2026-12-26 (plan
/// radio-continuity-revalidation, step 1): under a host NM actively
/// managing the phy, the daemon's hold on a fresh identity vif - its
/// adoption within ~20 ms of creation, wpa_supplicant's contention on
/// the vif - outlasts the previous three-attempt ~1.5 s budget: 125 of
/// 130 guest requests were refused at link_up though every exclusion
/// answered Ok, and the wins spread across minutes (Run A: 7 of 206)
/// show the window is finite. The widened budget waits the window out;
/// the total stays bounded because the identity handler blocks the poll
/// loop.
const IDENTITY_ATTEMPTS: usize = 5;
/// The waits between registration attempts, one per retry - the gaps
/// the budget spreads its five attempts over.
const IDENTITY_BACKOFF_MS: [u64; IDENTITY_ATTEMPTS - 1] = [250, 500, 750, 1000];
/// The bound on one attempt's wait for NM to release the vif after its
/// exclusion ([`wait_nm_release`]).
const NM_RELEASE_WAIT_MS: u64 = 750;
/// The poll interval inside that wait.
const NM_RELEASE_POLL_MS: u64 = 50;

/// Runs one registration attempt until it succeeds or the schedule runs
/// out, waiting `backoff_ms[i]` between attempt i+1 and i+2, and returns
/// the last refusal when the schedule is exhausted. The shape the
/// identity registration runs under ([`crate::identity::Backend::add`] on
/// [`Monitor`]): each attempt re-asserts the NM exclusion and retries the
/// whole sequence, and a registration that still meets the daemon loses
/// the identity, not the run.
fn register_with_retries<T>(
    name: &str,
    backoff_ms: &[u64],
    mut attempt: impl FnMut(usize) -> Result<T>,
) -> Result<T> {
    let attempts = backoff_ms.len() + 1;
    for n in 1..=attempts {
        match attempt(n) {
            Ok(v) => return Ok(v),
            Err(e) if n < attempts => {
                eprintln!(
                    "{name}: identity registration refused (attempt {n} of {attempts}): \
                     {e:#}; re-asserting the exclusion and retrying"
                );
                std::thread::sleep(std::time::Duration::from_millis(backoff_ms[n - 1]));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// Waits for NetworkManager to release `name`: polls its device table
/// until the vif appears in it as unmanaged on two consecutive reads,
/// bounded by `budget`. The blind 250 ms sleep this replaced guessed at
/// the daemon's adoption cycle; the wait reads NM's own state. Two reads
/// settle the verdict because a fresh vif is not in the table when the
/// wait starts (NM notices it ~20 ms after its creation, measured
/// 2026-12-26), reads unmanaged before NM adopts it (the journal's
/// transition runs unmanaged -> unavailable), and reads unmanaged again
/// once the exclusion lands - a single read cannot tell the first from
/// the last. A wait that runs out is not an error: the attempt proceeds,
/// and the retry budget decides.
fn wait_nm_release(name: &str, budget: std::time::Duration) {
    use std::process::{Command, Stdio};
    let start = std::time::Instant::now();
    let mut previous = false;
    loop {
        match Command::new("nmcli")
            .args(["-t", "-f", "DEVICE,STATE", "device"])
            .stderr(Stdio::null())
            .output()
        {
            Ok(out) if out.status.success() => {
                let now = nm_released(&String::from_utf8_lossy(&out.stdout), name);
                if previous && now {
                    return;
                }
                previous = now;
            }
            // nmcli gone, or NM not answering: nothing to wait for - the
            // exclusion skipped itself already.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            _ => {}
        }
        if start.elapsed() >= budget {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(NM_RELEASE_POLL_MS));
    }
}

/// Whether the device table shows `name` released: present in it, and
/// unmanaged - a state the journal also records with a suffix once the
/// exclusion lands (`unmanaged-user-explicit`), so the prefix decides.
/// A vif absent from the table is not released but too early: NM has not
/// noticed it yet.
fn nm_released(table: &str, name: &str) -> bool {
    table.lines().any(|line| {
        line.split(':').next() == Some(name)
            && line
                .rsplit(':')
                .next()
                .is_some_and(|state| state.starts_with("unmanaged"))
    })
}

/// Only our temporary netdevs are excluded. File capabilities are not needed
/// by nmcli: it uses the logged-in user's NetworkManager D-Bus permission.
/// An installed, running manager that refuses exclusion makes setup fail.
/// `wait_secs` bounds nmcli's wait for the manager: the creation paths give
/// it room to settle; the per-tick re-assertion ([`Monitor::reassert_nm_exclusion`])
/// does not stall the loop on a manager that is restarting.
/// Returns whether the exclusion ran: false when there is nothing to
/// exclude - nmcli is not installed, or the manager is not running - and
/// the caller skips the release wait ([`wait_nm_release`]) with it.
fn exclude_from_network_manager(name: &str, wait_secs: u8) -> Result<bool> {
    use std::process::{Command, Stdio};
    let running = Command::new("nmcli")
        .args(["--wait", "2", "-t", "-f", "RUNNING", "general"])
        .stderr(Stdio::null())
        .output();
    match running {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Ok(out) if out.stdout != b"running\n" => return Ok(false),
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
    Ok(true)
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
/// the Phase 0 spikes used it.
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
    let sa = sockaddr_ll(ifindex, ETH_P_ALL);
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

/// Every protocol: what the socket receives, and a send that names none.
const ETH_P_ALL: u16 = 0x0003;
/// 802.1X, mac80211's control port protocol.
const ETH_P_PAE: u16 = 0x888e;

/// The protocol a frame is sent under, which decides its rate on an mt76 radio.
///
/// The driver fixes the rate of management and group-addressed frames to the band's
/// lowest, and leaves a unicast data frame's to the firmware, whatever the radiotap
/// header asks for. With no station entry for the peer the firmware's is 1 Mb/s on
/// channel 6 (measured 2026-12-22), a rate 5 GHz does not have. mac80211 gives a frame
/// of the control port protocol `IEEE80211_TX_CTL_USE_MINRATE`, for which the driver
/// fixes the rate of a unicast data frame too (`ieee80211_tx_h_check_control_port_protocol`,
/// `mt76_connac2_mac_write_txwi_80211`, Linux 7.3.9). The protocol is the kernel's own
/// note on the packet: the frame's bytes are unchanged.
///
/// That fixed rate is the ceiling of this path, not a setting: connac2 picks it from
/// the sending interface's `basic_rates` alone, empty on a monitor vif, so it falls
/// back to the band's lowest legacy rate — OFDM 6 Mb/s at 5 GHz, CCK 1 Mb/s at
/// 2.4 GHz (`mt76_connac2_mac_tx_rate_val`, table `mt76_rates`). No other rate is
/// reachable here: connac2 never reads the radiotap rate, and a monitor vif has no
/// basic-rates or bitrate-mask API. 6 Mb/s at 5 GHz is the fastest the MT7921
/// injects a data frame.
fn tx_protocol(frame: &[u8]) -> u16 {
    let data = frame.first().is_some_and(|fc| fc & 0x0c == 0x08);
    let unicast = frame.get(4).is_some_and(|a| a & 0x01 == 0);
    if data && unicast {
        ETH_P_PAE
    } else {
        ETH_P_ALL
    }
}

fn sockaddr_ll(ifindex: u32, protocol: u16) -> libc::sockaddr_ll {
    let mut sa: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
    sa.sll_family = libc::AF_PACKET as u16;
    sa.sll_protocol = protocol.to_be();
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

/// A failed recreation can leave only some identities live, and a retry that
/// took the live list as its intent would return success with a slot the guest
/// still holds registered missing. Every attempt - move, return, and the
/// caller's recovery - receives the caller's confirmed MACs, the same
/// immutable snapshot, even for a same-channel recovery; a disabled slot
/// stays disabled and a superseded identity stays superseded.
fn retune(
    before: u16,
    channel: u16,
    identities: [Option<[u8; 6]>; 2],
    mut recreate: impl FnMut(u16, [Option<[u8; 6]>; 2]) -> Result<()>,
) -> Retune {
    let Err(e) = recreate(channel, identities) else {
        return Retune::Moved;
    };
    if before == 0 {
        // No channel to return to (unreachable in the poll loop, the
        // variant's doc): the failed move left the radio unverified.
        return Retune::Unverified(e);
    }
    match recreate(before, identities) {
        Ok(()) => Retune::RolledBack(e.context(format!("stayed on channel {before}"))),
        Err(return_err) => Retune::Unverified(return_err.context(format!(
            "move to channel {channel} failed ({e:#}), and so did the return to {before}"
        ))),
    }
}

#[cfg(test)]
mod tx_protocol_tests {
    use super::*;

    /// A frame's first ten bytes: frame control, duration, address 1.
    fn head(fc0: u8, addr1: [u8; 6]) -> Vec<u8> {
        let mut f = vec![fc0, 0, 0, 0];
        f.extend_from_slice(&addr1);
        f
    }

    #[test]
    fn only_unicast_data_goes_out_as_the_control_port_protocol() {
        let peer = [0xca, 0xa4, 0xde, 0x30, 0xa2, 0x4b];
        let mdns = [0x33, 0x33, 0, 0, 0, 0xfb];
        // QoS data and plain data to one station: the frames whose rate the driver
        // would otherwise leave to the firmware.
        assert_eq!(tx_protocol(&head(0x88, peer)), ETH_P_PAE);
        assert_eq!(tx_protocol(&head(0x08, peer)), ETH_P_PAE);
        // Group data and management, unicast or not, have a fixed rate already.
        assert_eq!(tx_protocol(&head(0x08, mdns)), ETH_P_ALL);
        assert_eq!(tx_protocol(&head(0xd0, [0xff; 6])), ETH_P_ALL);
        assert_eq!(tx_protocol(&head(0x40, peer)), ETH_P_ALL);
        // A runt names no receiver.
        assert_eq!(tx_protocol(&[0x88, 0]), ETH_P_ALL);
        assert_eq!(tx_protocol(&[]), ETH_P_ALL);
    }

    #[test]
    fn the_address_carries_the_protocol_in_network_order() {
        assert_eq!(
            sockaddr_ll(7, ETH_P_PAE).sll_protocol.to_ne_bytes(),
            [0x88, 0x8e]
        );
        assert_eq!(
            sockaddr_ll(7, ETH_P_ALL).sll_protocol.to_ne_bytes(),
            [0x00, 0x03]
        );
    }
}

#[cfg(test)]
mod channel_tests {
    use super::*;

    const STATION: [u8; 6] = [2, 1, 2, 3, 4, 5];
    const AWDL: [u8; 6] = [2, 1, 2, 3, 4, 6];

    #[test]
    fn failed_retune_restores_both_identities_from_before_the_teardown() {
        let desired = [Some(STATION), Some(AWDL)];
        for failed_slot in 0..2 {
            for target in [44, 149] {
                let mut live = desired;
                let mut calls = Vec::new();
                let outcome = retune(149, target, desired, |channel, identities| {
                    calls.push((channel, identities));
                    live = [None; 2];
                    for slot in 0..2 {
                        if calls.len() == 1 && slot == failed_slot {
                            bail!("injected identity {slot} EBUSY");
                        }
                        live[slot] = identities[slot];
                    }
                    Ok(())
                });
                match outcome {
                    Retune::RolledBack(e) => {
                        assert!(e.to_string().contains("stayed on channel 149"), "{e:#}");
                    }
                    other => panic!("{other:?}"),
                }
                // Every attempt - the move and the return alike - carries
                // the confirmed set, never the partial live list.
                assert_eq!(calls, vec![(target, desired), (149, desired)]);
                assert_eq!(live, desired);
            }
        }
    }

    #[test]
    fn successful_retune_replays_disabled_and_enabled_identity_slots() {
        for desired in [[None, None], [Some(STATION), None], [None, Some(AWDL)]] {
            let mut calls = Vec::new();
            let outcome = retune(149, 44, desired, |channel, identities| {
                calls.push((channel, identities));
                Ok(())
            });
            assert!(matches!(outcome, Retune::Moved), "{outcome:?}");
            assert_eq!(calls, vec![(44, desired)]);
        }
    }

    #[test]
    fn a_double_failure_is_unverified_and_initial_setup_has_no_return_channel() {
        let mut calls = Vec::new();
        let outcome = retune(149, 44, [None; 2], |channel, _| {
            calls.push(channel);
            bail!("injected");
        });
        match outcome {
            Retune::Unverified(e) => {
                // Both failures stay in the chain: the return's context
                // carries the move's.
                assert!(e.to_string().contains("and so did the return to 149"));
                assert!(e.chain().any(|cause| cause.to_string() == "injected"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(calls, vec![44, 149]);

        calls.clear();
        let outcome = retune(0, 149, [None; 2], |channel, _| {
            calls.push(channel);
            bail!("injected");
        });
        // No channel to return to: the failed move alone, unverified.
        match outcome {
            Retune::Unverified(e) => assert_eq!(e.to_string(), "injected"),
            other => panic!("{other:?}"),
        }
        assert_eq!(calls, vec![149]);
    }

    /// A fake radio standing in for the monitor across retune calls: the
    /// live identity slots and the channel each rebuild leaves behind, a
    /// log of every attempt's (channel, MACs), and a fault schedule. A
    /// rebuild tears the live slots down before rebuilding them - the
    /// measured shape of a failed move (module doc) - so the tests can
    /// watch what intent a retry carries.
    #[derive(Default)]
    struct FakeRadio {
        live: [Option<[u8; 6]>; 2],
        channel: u16,
        attempts: Vec<(u16, [Option<[u8; 6]>; 2])>,
        /// Which rebuild fails - counted over the whole sequence - and
        /// where.
        faults: Vec<Option<Fault>>,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Fault {
        /// An identity slot's registration is refused after the earlier
        /// slots are back - the measured EBUSY shape (module doc).
        Identity(usize),
        /// The rebuild fails before the monitor, the anchor or the socket
        /// exists: the radio is gone, not merely half-restored.
        Early,
    }

    impl FakeRadio {
        fn fault(&self, call: usize) -> Option<Fault> {
            self.faults.get(call).copied().flatten()
        }

        fn rebuild(&mut self, channel: u16, desired: [Option<[u8; 6]>; 2]) -> Result<()> {
            let call = self.attempts.len();
            self.attempts.push((channel, desired));
            // Teardown first: the old vifs go before the new ones are
            // made, so a rebuild that fails partway leaves the live
            // slots torn down (module doc).
            self.live = [None; 2];
            self.channel = 0;
            if self.fault(call) == Some(Fault::Early) {
                bail!("interface creation refused");
            }
            // The radio exists: the channel lands with the pin, before
            // the identities (radio.rs `recreate`).
            self.channel = channel;
            for slot in 0..2 {
                let Some(mac) = desired[slot] else {
                    continue;
                };
                if self.fault(call) == Some(Fault::Identity(slot)) {
                    bail!("identity {slot} registration refused (EBUSY)");
                }
                self.live[slot] = Some(mac);
            }
            Ok(())
        }
    }

    /// What one run of the loop's policy left behind.
    struct PolicyRun {
        attempts: Vec<(u16, [Option<[u8; 6]>; 2])>,
        live: [Option<[u8; 6]>; 2],
        channel: u16,
        published: bool,
    }

    /// Runs one scenario through the fake radio and the main loop's retune
    /// policy (main.rs): a move that returns Moved publishes the channel;
    /// RolledBack re-pends the request and the next tick retries it;
    /// Unverified suspends traffic and recovers once on the requested
    /// channel - verifying the rebuilt radio the way Monitor::verify
    /// does - and a failed recovery ends the run without publishing. The
    /// loop is bounded to `ticks` so a policy that re-pends forever
    /// cannot spin.
    fn run_policy(
        radio: &mut FakeRadio,
        confirmed: [Option<[u8; 6]>; 2],
        request: u16,
        ticks: usize,
    ) -> PolicyRun {
        let start = radio.attempts.len();
        let mut published = false;
        let mut pending = Some(request);
        for _ in 0..ticks {
            let Some(ch) = pending.take() else {
                break;
            };
            // The set_channel wrapper, mirrored: the channel the radio
            // holds and the caller's confirmed set - never a snapshot of
            // the live list.
            let before = radio.channel;
            let outcome = retune(before, ch, confirmed, |target, desired| {
                radio.rebuild(target, desired)
            });
            match outcome {
                Retune::Moved => {
                    published = true;
                    break;
                }
                Retune::RolledBack(_) => {
                    // The request stays pending; the next tick retries.
                    pending = Some(ch);
                }
                Retune::Unverified(_) => {
                    // One bounded recovery on the requested channel,
                    // then the verification before resuming.
                    if radio.rebuild(ch, confirmed).is_ok() {
                        assert_eq!(radio.live, confirmed);
                        assert_eq!(radio.channel, ch);
                        published = true;
                    }
                    // A failed recovery ends the run: no publish, no
                    // traffic from partial state.
                    break;
                }
            }
        }
        PolicyRun {
            attempts: radio.attempts[start..].to_vec(),
            live: radio.live,
            channel: radio.channel,
            published,
        }
    }

    /// The production retry boundary the gate exists for
    /// (docs/project-log.md, Gate 1): a move whose rollback also fails
    /// leaves the live list torn down partway, and the attempt that
    /// follows must carry the confirmed set - both MACs - not that
    /// partial list, or the radio resumes with a slot the guest still
    /// holds registered missing. The evidence table's three rows: no
    /// fault, the target faulted only, and the target and the return
    /// faulted.
    #[test]
    fn the_retry_boundary_carries_the_confirmed_set_never_the_partial_live_list() {
        let confirmed = [Some(STATION), Some(AWDL)];

        // No fault: the move succeeds first time, both MACs replayed.
        let mut radio = FakeRadio {
            live: confirmed,
            channel: 149,
            ..Default::default()
        };
        let run = run_policy(&mut radio, confirmed, 44, 3);
        assert!(run.published);
        assert_eq!(run.attempts, vec![(44, confirmed)]);
        assert_eq!(run.live, confirmed);
        assert_eq!(run.channel, 44);

        // The target faulted only: the move fails, the return verifies,
        // and the retry moves with the confirmed set.
        let mut radio = FakeRadio {
            live: confirmed,
            channel: 149,
            faults: vec![Some(Fault::Identity(1))],
            ..Default::default()
        };
        let run = run_policy(&mut radio, confirmed, 44, 3);
        assert!(run.published);
        assert_eq!(
            run.attempts,
            vec![(44, confirmed), (149, confirmed), (44, confirmed)]
        );
        assert_eq!(run.live, confirmed);
        assert_eq!(run.channel, 44);

        // The target and the return faulted: unverified, so the policy
        // recovers once on the requested channel. Every attempt - the
        // move, the return and the recovery - carries the confirmed set;
        // the partial live list the failed return left behind
        // ([Some(STATION), None]) is intent for nothing.
        let mut radio = FakeRadio {
            live: confirmed,
            channel: 149,
            faults: vec![Some(Fault::Identity(1)), Some(Fault::Identity(1))],
            ..Default::default()
        };
        let run = run_policy(&mut radio, confirmed, 44, 3);
        assert!(run.published);
        assert_eq!(
            run.attempts,
            vec![(44, confirmed), (149, confirmed), (44, confirmed)]
        );
        assert_eq!(run.live, confirmed);
        assert_eq!(run.channel, 44);
    }

    /// A same-channel heal: the request equals the channel the radio
    /// holds, so the return is to the same channel. A faulted move rolls
    /// back onto the channel it never left, with the confirmed set, and
    /// the retry heals.
    #[test]
    fn a_same_channel_heal_rolls_back_onto_the_channel_it_never_left() {
        let confirmed = [Some(STATION), Some(AWDL)];
        let mut radio = FakeRadio {
            live: confirmed,
            channel: 44,
            faults: vec![Some(Fault::Identity(1))],
            ..Default::default()
        };
        let run = run_policy(&mut radio, confirmed, 44, 3);
        assert!(run.published);
        assert_eq!(
            run.attempts,
            vec![(44, confirmed), (44, confirmed), (44, confirmed)]
        );
        assert_eq!(run.live, confirmed);
        assert_eq!(run.channel, 44);
    }

    /// A disabled identity slot: the guest dropped the AWDL identity, the
    /// confirmed set carries None, and no retune restores the old MAC -
    /// the rebuild tears a stale slot down and leaves it down.
    #[test]
    fn a_disabled_identity_slot_is_never_restored_by_a_retune() {
        let confirmed = [Some(STATION), None];
        // A stale AWDL vif still live while the confirmed set says the
        // identity is disabled.
        let mut radio = FakeRadio {
            live: [Some(STATION), Some(AWDL)],
            channel: 149,
            faults: vec![Some(Fault::Identity(0))],
            ..Default::default()
        };
        let run = run_policy(&mut radio, confirmed, 44, 3);
        assert!(run.published);
        assert_eq!(
            run.attempts,
            vec![(44, confirmed), (149, confirmed), (44, confirmed)]
        );
        assert_eq!(run.live, confirmed);
        assert!(run.live[1].is_none());
    }

    /// A failure before the radio exists: the rebuild fails before the
    /// monitor, the anchor or the socket - the radio is gone, not merely
    /// half-restored. A move's failure with a verified return stays a
    /// rollback; both failures leave the run to recover on the request.
    #[test]
    fn a_failure_before_the_radio_exists_leaves_nothing_to_verify() {
        let confirmed = [Some(STATION), Some(AWDL)];

        // The move fails early; the return verifies: a rollback.
        let mut radio = FakeRadio {
            live: confirmed,
            channel: 149,
            faults: vec![Some(Fault::Early)],
            ..Default::default()
        };
        let run = run_policy(&mut radio, confirmed, 44, 3);
        assert!(run.published);
        assert_eq!(
            run.attempts,
            vec![(44, confirmed), (149, confirmed), (44, confirmed)]
        );
        assert_eq!(run.live, confirmed);
        assert_eq!(run.channel, 44);

        // The move and the return both fail early: unverified with no
        // radio at all, and the recovery rebuilds it on the request.
        let mut radio = FakeRadio {
            live: confirmed,
            channel: 149,
            faults: vec![Some(Fault::Early), Some(Fault::Early)],
            ..Default::default()
        };
        let run = run_policy(&mut radio, confirmed, 44, 3);
        assert!(run.published);
        assert_eq!(
            run.attempts,
            vec![(44, confirmed), (149, confirmed), (44, confirmed)]
        );
        assert_eq!(run.live, confirmed);
        assert_eq!(run.channel, 44);
    }

    /// A persistent failure: every rebuild - the move, the return and the
    /// single recovery - is refused. The attempts stay bounded, nothing
    /// publishes over partial state, and the run ends; main.rs closes
    /// the client and releases the radio through its normal cleanup,
    /// which this policy's break is what that cleanup follows.
    #[test]
    fn a_persistent_failure_bounds_the_attempts_and_publishes_nothing() {
        let confirmed = [Some(STATION), Some(AWDL)];
        let mut radio = FakeRadio {
            live: confirmed,
            channel: 149,
            faults: vec![
                Some(Fault::Identity(1)),
                Some(Fault::Identity(1)),
                Some(Fault::Identity(1)),
            ],
            ..Default::default()
        };
        let run = run_policy(&mut radio, confirmed, 44, 5);
        assert!(!run.published);
        // Bounded: one move, one return, one recovery - and no fourth.
        assert_eq!(
            run.attempts,
            vec![(44, confirmed), (149, confirmed), (44, confirmed)]
        );
        // The partial state the last failed rebuild left: the guest's
        // AWDL identity is not live, and nothing resumed over it.
        assert_eq!(run.live, [Some(STATION), None]);
        assert_eq!(run.channel, 44);
    }

    /// After a recovered retune, the guest rotates or disables the AWDL
    /// identity: the confirmed set now carries the new MAC or None, and
    /// every later retune's intent is that set - the old MAC stays gone
    /// from every attempt and from the live list.
    #[test]
    fn a_rotated_or_disabled_identity_stays_gone_across_later_retunes() {
        const ROTATED: [u8; 6] = [2, 1, 2, 3, 4, 7];
        for (label, ending) in [
            ("rotated", [Some(STATION), Some(ROTATED)]),
            ("disabled", [Some(STATION), None]),
        ] {
            // A recovered retune: the move and the return fault, the
            // recovery verifies on the request.
            let mut radio = FakeRadio {
                live: [Some(STATION), Some(AWDL)],
                channel: 149,
                faults: vec![Some(Fault::Identity(1)), Some(Fault::Identity(1))],
                ..Default::default()
            };
            let first = run_policy(&mut radio, [Some(STATION), Some(AWDL)], 44, 3);
            assert!(first.published, "{label}");
            assert_eq!(first.live, [Some(STATION), Some(AWDL)], "{label}");

            // The guest rotates or disables the AWDL identity; the next
            // retune's intent is the new confirmed set.
            let second = run_policy(&mut radio, ending, 149, 3);
            assert!(second.published, "{label}");
            assert_eq!(second.live, ending, "{label}");
            assert_eq!(second.channel, 149, "{label}");
            // The old MAC is intent for nothing: no attempt of the
            // second retune carries it.
            for (channel, macs) in &second.attempts {
                assert_eq!(*channel, 149, "{label}");
                assert_ne!(macs[1], Some(AWDL), "{label}");
            }
        }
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

#[cfg(test)]
mod registration_tests {
    use super::*;

    /// The device-table read the release wait decides on: released is
    /// present-and-unmanaged - the state with the suffix the exclusion's
    /// landing carries included; a managed state is the exclusion not yet
    /// landed, or NM adopting the vif; an absent vif is NM not having
    /// noticed it yet (~20 ms after its creation, measured 2026-12-26).
    #[test]
    fn the_release_wait_reads_nm_s_device_table() {
        // Identity vifs carry no colon - the table's device field is the
        // name whole (identity_name keeps the monitor's name and a slot).
        let table = "wlo1:disconnected\nreimstaho5e6ai1:unmanaged\n";
        assert!(nm_released(table, "reimstaho5e6ai1"));
        // The exclusion's landing records the state with a suffix.
        assert!(nm_released(
            "reimstaho5e6ai1:unmanaged-user-explicit\n",
            "reimstaho5e6ai1"
        ));
        // NM holds the vif in a managed state: the exclusion has not
        // landed, or NM is adopting the vif.
        assert!(!nm_released(
            "reimstaho5e6ai1:unavailable\nwlo1:disconnected\n",
            "reimstaho5e6ai1"
        ));
        assert!(!nm_released(
            "reimstaho5e6ai1:disconnected\n",
            "reimstaho5e6ai1"
        ));
        // Too early: the vif is not in the table at all.
        assert!(!nm_released("wlo1:disconnected\n", "reimstaho5e6ai1"));
        // Another device's state never decides for this one.
        assert!(!nm_released("wlo1:unmanaged\n", "reimstaho5e6ai1"));
    }

    /// The budget the widened registration runs under (measured
    /// 2026-12-26, plan radio-continuity-revalidation, step 1): five
    /// attempts - the contention window outlasts the old three - with
    /// growing waits, and a bounded total because the identity handler
    /// blocks the poll loop.
    #[test]
    fn the_registration_budget_is_widened_and_bounded() {
        assert_eq!(IDENTITY_ATTEMPTS, 5);
        assert_eq!(IDENTITY_BACKOFF_MS.len(), IDENTITY_ATTEMPTS - 1);
        assert!(
            IDENTITY_BACKOFF_MS.windows(2).all(|w| w[0] <= w[1]),
            "the waits grow"
        );
        // The waits plus every attempt's release wait stay bounded.
        let total: u64 =
            IDENTITY_BACKOFF_MS.iter().sum::<u64>() + NM_RELEASE_WAIT_MS * IDENTITY_ATTEMPTS as u64;
        assert!(total <= 6_500, "budget total {total} ms");
    }

    /// The retry loop's shape: an attempt that meets the daemon's hold and
    /// wins later succeeds; one that never wins is refused after exactly
    /// the budget - not an attempt early or late; a first-attempt success
    /// never waits.
    #[test]
    fn the_retry_loop_ends_on_the_budget_not_before() {
        // Zeroed waits: the loop's shape, not its timing.
        let mut seen = Vec::new();
        let outcome = register_with_retries("reimsx:i1", &[0; 4], |n| {
            seen.push(n);
            if n < 4 {
                bail!("RTM_SETLINK up ... os error 16");
            }
            Ok(())
        });
        assert!(outcome.is_ok());
        assert_eq!(seen, [1, 2, 3, 4]);

        let mut attempts = 0;
        let outcome = register_with_retries("reimsx:i1", &[0; 4], |_| -> Result<()> {
            attempts += 1;
            bail!("injected");
        });
        assert!(outcome.is_err());
        assert_eq!(attempts, IDENTITY_ATTEMPTS);

        let outcome = register_with_retries("reimsx:i1", &[0; 4], |_| Ok(()));
        assert!(outcome.is_ok());
    }
}
