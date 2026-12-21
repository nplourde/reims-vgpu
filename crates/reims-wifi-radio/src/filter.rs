//! What the guest may put on the air, and what of the air it sees.
//!
//! The guest is untrusted and the helper holds CAP_NET_RAW on a real radio: unfiltered, a
//! guest could kick the neighbours off their networks, beacon as any AP, or transmit as any
//! device. And the monitor vif hears every frame on the channel, most of them other
//! people's traffic that is none of the guest's business.
//!
//! The guest's addresses are not all known up front: the device registers the station MAC
//! (SET_MAC), but AWDL picks a random, locally administered address and rotates it, and
//! nothing tells the helper. So the filter learns them from what the guest sends: a frame
//! that passes the TX rules makes its transmitter one of the guest's addresses, and unicast
//! on the air is shown to the guest only when it is aimed at one of them.

use std::collections::{BTreeMap, btree_map::Entry};

/// AWDL's fixed BSSID: every AWDL data frame carries it as address 3.
pub const AWDL_BSSID: [u8; 6] = [0x00, 0x25, 0x00, 0xff, 0x94, 0x73];

/// How many guest addresses are remembered: the station MAC plus a few AWDL rotations.
const MAX_GUEST_ADDRS: usize = 8;

/// How many frame classes `observe` will name before it only counts within them.
const MAX_DIAG_CLASSES: usize = 24;

/// The frame types of the first frame-control byte.
const TYPE_MGMT: u8 = 0;
const TYPE_CTRL: u8 = 1;
const TYPE_DATA: u8 = 2;

/// Management subtypes the guest never has a reason to send: beacons and probe responses
/// (the guest is no AP; its BSS is the QEMU device's), ATIM, and the two that end other
/// stations' associations.
const MGMT_REFUSED: [u8; 5] = [0x5, 0x8, 0x9, 0xa, 0xc];

/// Why a guest frame did not go to the air, for the helper's one-line notices.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Refused {
    /// Too short to carry a transmitter address.
    Short,
    /// A control frame: RTS/CTS/ACK are the hardware's to send.
    Control,
    /// A management subtype only an AP or an attacker sends.
    Subtype(u8),
    /// The transmitter is not an address the guest may use.
    Transmitter,
}

/// The guest's addresses, and the host interface's, which the guest may never wear.
#[derive(Debug, Default)]
pub struct Filter {
    station: Option<[u8; 6]>,
    learned: Vec<[u8; 6]>,
    host: Option<[u8; 6]>,
    /// The BSSID the guest's AUTH/ASSOC requests named: the guest is joining, or
    /// has joined, that BSS, so its group-addressed data is for the guest (rx).
    bssid: Option<[u8; 6]>,
    explicit: Option<[Option<[u8; 6]>; 2]>,
    /// Withhold real access points' discovery frames from the guest (see `rx`).
    hide_infra: bool,
    /// How many discovery frames `hide_infra` has withheld, for the stats line.
    hidden_infra: u64,
    /// Candidate peer traffic and acknowledgements, counted by class.
    diagnoses: BTreeMap<String, u64>,
}

fn addr(frame: &[u8], at: usize) -> Option<[u8; 6]> {
    frame.get(at..at + 6).map(|a| a.try_into().unwrap())
}

fn is_group(a: &[u8; 6]) -> bool {
    a[0] & 0x01 != 0
}

fn is_local(a: &[u8; 6]) -> bool {
    a[0] & 0x02 != 0
}

fn hex(a: &[u8]) -> String {
    a.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

impl Filter {
    pub fn new(host: Option<[u8; 6]>, hide_infra: bool) -> Self {
        Self {
            host,
            hide_infra,
            ..Default::default()
        }
    }

    /// The station MAC the device registered (SET_MAC). A fresh registration is
    /// the guest taking up a new identity, which leaves any BSS it had joined.
    pub fn set_station(&mut self, mac: [u8; 6]) {
        self.station = Some(mac);
        self.bssid = None;
    }

    fn is_guest(&self, a: &[u8; 6]) -> bool {
        if let Some(ids) = self.explicit {
            return ids.contains(&Some(*a));
        }
        self.station.as_ref() == Some(a) || self.learned.contains(a)
    }

    /// Negotiated identities replace learning, including retired rotations.
    pub fn identities(&mut self, ids: [Option<[u8; 6]>; 2]) {
        self.explicit = Some(ids);
        self.station = ids[0];
        self.learned.clear();
    }

    fn learn(&mut self, a: [u8; 6]) {
        if self.station == Some(a) {
            return;
        }
        if let Some(i) = self.learned.iter().position(|x| *x == a) {
            self.learned.remove(i);
        } else if self.learned.len() == MAX_GUEST_ADDRS {
            self.learned.remove(0);
        }
        self.learned.push(a);
    }

    /// Whether the guest's frame may go to the air; one that may makes its transmitter one
    /// of the guest's addresses. The transmitter must be the registered station MAC or a
    /// locally administered address (AWDL's are), never a group address and never the
    /// host's own: the guest cannot pass as a real device's burned-in address.
    pub fn tx(&mut self, frame: &[u8]) -> Result<(), Refused> {
        let fc = *frame.first().ok_or(Refused::Short)?;
        let (ty, sub) = ((fc >> 2) & 0x3, fc >> 4);
        if ty == TYPE_CTRL {
            return Err(Refused::Control);
        }
        // Note the BSS the guest joins and leaves before any refusal: the
        // deauths it sends are refused by MGMT_REFUSED below, yet they still
        // mean the guest no longer lives in that BSS, and the AUTH and
        // (RE)ASSOC requests name their target in addr1 even though a
        // not-yet-associated guest may send other frames too.
        if ty == TYPE_MGMT {
            if matches!(sub, 0 | 2 | 11) {
                self.bssid = addr(frame, 4);
            } else if matches!(sub, 10 | 12) {
                self.bssid = None;
            }
        }
        if ty == TYPE_MGMT && MGMT_REFUSED.contains(&sub) {
            return Err(Refused::Subtype(sub));
        }
        let ta = addr(frame, 10).ok_or(Refused::Short)?;
        let allowed = !is_group(&ta)
            && self.host != Some(ta)
            && if self.explicit.is_some() {
                self.is_guest(&ta)
            } else {
                self.station == Some(ta) || is_local(&ta)
            };
        if !allowed {
            return Err(Refused::Transmitter);
        }
        if self.explicit.is_none() {
            self.learn(ta);
        }
        Ok(())
    }

    /// Whether a frame heard on the air is the guest's to see: unicast to one of its
    /// addresses; group-addressed management (AWDL's action frames); group-addressed AWDL
    /// data. Not the host card's own traffic, nor the guest's own frames echoing back, nor
    /// anyone else's unicast or data. With `hide_infra`, the infrastructure discovery a
    /// guest would join a neighbour's network from - real access points' beacons and probe
    /// responses - is withheld too, leaving AWDL peer-to-peer alone.
    pub fn rx(&mut self, frame: &[u8]) -> bool {
        let Some(&fc) = frame.first() else {
            return false;
        };
        let ty = (fc >> 2) & 0x3;
        let Some(ra) = addr(frame, 4) else {
            return false;
        };
        if let Some(ta) = addr(frame, 10)
            && (self.host == Some(ta) || (ty != TYPE_CTRL && self.is_guest(&ta)))
        {
            return false;
        }
        // Infrastructure discovery: a beacon or probe response names an access point the
        // guest could join, and a guest that keeps hearing one keeps arming a join to it -
        // measured 2026-12-18, the guest cycled join attempts against networks it could
        // not finish, each stalling in auth until WCL aborted it, and its AWDL starved
        // of a channel all the while. An AirDrop guest wants AWDL peer-to-peer, not a
        // neighbour's network, so with hide_infra every real access point's discovery is
        // withheld, whichever address it answers to: a real BSS is burned-in
        // (universally administered), while AWDL peers randomise locally administered
        // ones and AWDL's own BSSID is fixed.
        if self.hide_infra && ty == TYPE_MGMT && matches!(fc >> 4, 0x5 | 0x8) {
            let awdl = match addr(frame, 16) {
                Some(b) => b == AWDL_BSSID || is_local(&b),
                None => false,
            };
            if !awdl {
                self.hidden_infra += 1;
                return false;
            }
        }
        if !is_group(&ra) {
            return self.is_guest(&ra);
        }
        match ty {
            TYPE_MGMT => true,
            // AWDL's own, and the BSS the guest joined: its broadcast DHCP and
            // ARP replies arrive group-addressed (measured 2026-12-18: the
            // join completed on the air yet the guest kept 169.254.x because
            // the DHCP OFFER was filtered here).
            TYPE_DATA => {
                let bssid = match frame.get(1).map(|f| f & 3) {
                    Some(0) => addr(frame, 16),
                    Some(1) => addr(frame, 4),
                    Some(2) => addr(frame, 10),
                    _ => None,
                };
                bssid == Some(AWDL_BSSID) || (self.bssid.is_some() && bssid == self.bssid)
            }
            _ => false,
        }
    }

    /// Count candidate peer traffic and return each class's first header.
    /// This runs before the receive filter, so a sighting is not proof of
    /// delivery. Different BSSIDs alone do not identify AWDL: infrastructure
    /// traffic to the station also appears here. Group vendor actions are
    /// identified by the AWDL signature, subtype and transmitter. An ACK has
    /// no transmitter address, so its receiver identifies only our destination
    /// identity, not which peer acknowledged which frame.
    pub fn observe(&mut self, frame: &[u8]) -> Option<String> {
        let &fc = frame.first()?;
        let ty = (fc >> 2) & 0x3;
        let a1 = addr(frame, 4)?;
        let a2 = addr(frame, 10);
        let to_us = self.is_guest(&a1);
        let from_us = a2.is_some_and(|a| self.is_guest(&a));
        let class = if ty == TYPE_CTRL {
            if fc != 0xd4 || !to_us || frame.len() < 10 {
                return None;
            }
            let identity = if self.explicit.is_some_and(|ids| ids[1] == Some(a1)) {
                "awdl"
            } else if self.station == Some(a1) {
                "station"
            } else {
                "learned"
            };
            format!("ack to guest {identity}")
        } else if ty == TYPE_DATA {
            let bssid = match frame.get(1).map(|f| f & 3) {
                Some(0) => addr(frame, 16),
                Some(1) => Some(a1),
                Some(2) => a2,
                _ => None,
            }?;
            let dir = if to_us {
                "to guest"
            } else if from_us {
                "from guest"
            } else if is_group(&a1) && is_local(&bssid) && Some(bssid) != self.bssid {
                // Candidate peer-to-peer traffic, not proof of an AWDL link.
                "stranger group"
            } else {
                return None;
            };
            format!("data {dir} fc {fc:02x} bssid {}", hex(&bssid))
        } else if ty == TYPE_MGMT
            && fc >> 4 == 13
            && frame.get(24..29) == Some(&[127, 0x00, 0x17, 0xf2, 8])
        {
            let subtype = frame.get(29).copied().unwrap_or(0xff);
            let direction = if to_us {
                "to guest"
            } else if from_us {
                "from guest"
            } else if is_group(&a1) {
                "group"
            } else {
                return None;
            };
            format!(
                "awdl action {direction} subtype {subtype} from {}",
                hex(&a2?)
            )
        } else if ty == TYPE_MGMT && fc >> 4 == 13 && (to_us || from_us) {
            let cat = frame.get(24).copied().unwrap_or(0xff);
            format!(
                "action {} cat {cat}",
                if to_us { "to guest" } else { "from guest" }
            )
        } else {
            return None;
        };
        let classes_full = self.diagnoses.len() >= MAX_DIAG_CLASSES;
        match self.diagnoses.entry(class.clone()) {
            Entry::Occupied(mut e) => {
                *e.get_mut() += 1;
                None
            }
            Entry::Vacant(_) if classes_full => None,
            Entry::Vacant(e) => {
                e.insert(1);
                let head = frame
                    .iter()
                    .take(64)
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                Some(format!("first {class}: {head}"))
            }
        }
    }

    /// The bounded `observe` tally as one line for the stats log.
    pub fn diagnoses(&self) -> String {
        self.diagnoses
            .iter()
            .map(|(class, n)| format!("{class}={n}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// How many infrastructure discovery frames `hide_infra` has withheld from the
    /// guest, for the helper's stats line.
    pub fn hidden_infra(&self) -> u64 {
        self.hidden_infra
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_identities_do_not_relearn_retired_addresses() {
        let mut f = filter();
        f.identities([Some(STA), Some(AWDL)]);
        assert!(f.tx(&frame(0xd0, BCAST, AWDL, AWDL_BSSID)).is_ok());
        assert!(f.rx(&frame(0x08, AWDL, PEER, AWDL_BSSID)));
        f.identities([Some(STA), None]);
        assert!(!f.rx(&frame(0x08, AWDL, PEER, AWDL_BSSID)));
        assert_eq!(
            f.tx(&frame(0xd0, BCAST, AWDL, AWDL_BSSID)),
            Err(Refused::Transmitter)
        );
        assert!(f.rx(&frame(0x08, STA, PEER, AWDL_BSSID)));
    }

    const STA: [u8; 6] = [0x52, 0x54, 0x00, 0x11, 0x22, 0x33];
    const AWDL: [u8; 6] = [0x6a, 0x01, 0x02, 0x03, 0x04, 0x05];
    const HOST: [u8; 6] = [0x38, 0xd5, 0x7a, 0x2f, 0x5f, 0x93];
    const PEER: [u8; 6] = [0x7e, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
    const BCAST: [u8; 6] = [0xff; 6];
    const NEIGHBOUR: [u8; 6] = [0x00, 0x1b, 0x63, 0x01, 0x02, 0x03];
    /// A real access point's burned-in BSSID: universally administered, so not an
    /// AWDL peer's randomised address and not AWDL's fixed BSSID.
    const REAL_AP: [u8; 6] = [0x68, 0x4a, 0x76, 0x23, 0xc5, 0xc6];

    fn frame(fc: u8, a1: [u8; 6], a2: [u8; 6], a3: [u8; 6]) -> Vec<u8> {
        let mut f = vec![0u8; 24];
        f[0] = fc;
        f[4..10].copy_from_slice(&a1);
        f[10..16].copy_from_slice(&a2);
        f[16..22].copy_from_slice(&a3);
        f
    }

    fn filter() -> Filter {
        let mut f = Filter::new(Some(HOST), false);
        f.set_station(STA);
        f
    }

    #[test]
    fn the_guest_sends_as_itself_and_nothing_an_ap_or_attacker_would() {
        let mut f = filter();
        // AWDL action frame from the guest's random address, and station data.
        assert_eq!(f.tx(&frame(0xd0, BCAST, AWDL, AWDL_BSSID)), Ok(()));
        assert_eq!(f.tx(&frame(0x08, PEER, STA, AWDL_BSSID)), Ok(()));
        assert_eq!(f.tx(&frame(0x40, BCAST, STA, BCAST)), Ok(()));
        // Deauth, disassoc, beacon, probe response: refused whoever sends them.
        for fc in [0xc0, 0xa0, 0x80, 0x50] {
            assert_eq!(
                f.tx(&frame(fc, BCAST, AWDL, AWDL)),
                Err(Refused::Subtype(fc >> 4)),
                "{fc:#x}"
            );
        }
        // RTS/CTS/ACK are the hardware's.
        assert_eq!(f.tx(&frame(0xb4, PEER, AWDL, BCAST)), Err(Refused::Control));
        // A burned-in address that is not the station's, the host's, a group address.
        for ta in [NEIGHBOUR, HOST, BCAST] {
            assert_eq!(
                f.tx(&frame(0x08, PEER, ta, AWDL_BSSID)),
                Err(Refused::Transmitter)
            );
        }
        assert_eq!(f.tx(&[0x08, 0, 0, 0]), Err(Refused::Short));
    }

    #[test]
    fn the_guest_sees_its_own_unicast_and_the_group_frames_it_needs() {
        let mut f = filter();
        // Before the guest ever used its AWDL address, unicast to it is a stranger's.
        assert!(!f.rx(&frame(0x08, AWDL, PEER, AWDL_BSSID)));
        f.tx(&frame(0xd0, BCAST, AWDL, AWDL_BSSID)).unwrap();
        assert!(f.rx(&frame(0x08, AWDL, PEER, AWDL_BSSID)));
        assert!(f.rx(&frame(0x08, STA, PEER, AWDL_BSSID)));
        // Group management (AWDL action, beacons) and AWDL group data.
        assert!(f.rx(&frame(0xd0, BCAST, PEER, AWDL_BSSID)));
        assert!(f.rx(&frame(0x80, BCAST, NEIGHBOUR, NEIGHBOUR)));
        assert!(f.rx(&frame(0x08, BCAST, PEER, AWDL_BSSID)));
        // Not: neighbours' unicast or group data, the host's own frames, the guest's echo.
        assert!(!f.rx(&frame(0x08, PEER, NEIGHBOUR, NEIGHBOUR)));
        assert!(!f.rx(&frame(0x08, BCAST, NEIGHBOUR, NEIGHBOUR)));
        assert!(!f.rx(&frame(0xd0, BCAST, HOST, BCAST)));
        assert!(!f.rx(&frame(0xd0, BCAST, AWDL, AWDL_BSSID)));
        // An ACK to the guest has only a receiver address.
        let mut ack = vec![0u8; 10];
        ack[0] = 0xd4;
        ack[4..10].copy_from_slice(&AWDL);
        assert!(f.rx(&ack));
    }

    #[test]
    fn rotated_addresses_age_out() {
        let mut f = filter();
        let mut first = AWDL;
        f.tx(&frame(0xd0, BCAST, first, AWDL_BSSID)).unwrap();
        for i in 0..MAX_GUEST_ADDRS as u8 {
            let mut a = AWDL;
            a[5] = 0x80 + i;
            f.tx(&frame(0xd0, BCAST, a, AWDL_BSSID)).unwrap();
        }
        assert!(!f.rx(&frame(0x08, first, PEER, AWDL_BSSID)));
        // The station MAC never ages out.
        assert!(f.rx(&frame(0x08, STA, PEER, AWDL_BSSID)));
        first[5] = 0x80;
        assert!(f.rx(&frame(0x08, first, PEER, AWDL_BSSID)));
    }

    #[test]
    fn group_data_reaches_the_guest_only_for_the_bss_it_joined() {
        const BSS: [u8; 6] = [0x58, 0xe6, 0xc5, 0x15, 0x24, 0xb5];
        let mut f = filter();
        // Before joining anything, a foreign BSS's broadcast data is not the
        // guest's; the guest's AUTH names the BSS it joins.
        assert!(!f.rx(&frame(0x08, BCAST, BSS, BSS)));
        assert_eq!(f.tx(&frame(0x00, BSS, STA, BSS)), Ok(())); // ASSOC-REQ
        assert!(f.rx(&frame(0x08, BCAST, BSS, BSS))); // its DHCP OFFER
        let mut other = BSS;
        other[5] += 1;
        assert!(!f.rx(&frame(0x08, BCAST, other, other)));
        // Deauthing leaves the BSS; the frame is refused on the air, yet the
        // bookkeeping still happens.
        let _ = f.tx(&frame(0xc0, BSS, STA, BSS)); // DEAUTH
        assert!(!f.rx(&frame(0x08, BCAST, BSS, BSS)));
    }

    #[test]
    fn observe_counts_candidate_data_and_directed_setup_actions() {
        let mut f = filter();
        f.identities([Some(STA), Some(AWDL)]);
        // Candidate unicast data on another BSSID is reported once.
        let line = f
            .observe(&frame(0x08, AWDL, PEER, PEER))
            .expect("first frame of a class");
        assert!(line.starts_with("first data to guest fc 08 bssid 7e:aa:bb:cc:dd:ee: 08 00"));
        assert!(f.observe(&frame(0x08, AWDL, PEER, PEER)).is_none());
        // A setup action aimed at the guest is named by its category.
        let mut act = frame(0xd0, AWDL, PEER, PEER);
        act.push(127); // the Apple AWDL vendor action's category
        assert!(
            f.observe(&act)
                .expect("action class")
                .contains("action to guest cat 127")
        );
        // The guest's own frames to a stranger are the other half of a transfer.
        assert!(
            f.observe(&frame(0x08, PEER, AWDL, PEER))
                .expect("from-guest class")
                .contains("from guest")
        );
        // Group data on a local BSSID counts; a burned-in neighbour's does not.
        assert!(
            f.observe(&frame(0x08, BCAST, PEER, PEER))
                .expect("stranger-group class")
                .contains("stranger group")
        );
        assert!(
            f.observe(&frame(0x08, BCAST, NEIGHBOUR, NEIGHBOUR))
                .is_none()
        );
        assert!(
            f.diagnoses()
                .contains("data to guest fc 08 bssid 7e:aa:bb:cc:dd:ee=2")
        );
    }

    #[test]
    fn observe_counts_broadcast_awdl_actions_and_separates_ack_identities() {
        let mut f = filter();
        f.identities([Some(STA), Some(AWDL)]);
        let mut action = frame(0xd0, BCAST, PEER, AWDL_BSSID);
        action.extend_from_slice(&[127, 0x00, 0x17, 0xf2, 8, 3]);
        assert!(
            f.observe(&action)
                .unwrap()
                .contains("awdl action group subtype 3 from 7e:aa:bb:cc:dd:ee")
        );
        assert!(f.observe(&action).is_none());
        action[29] = 0;
        assert!(f.observe(&action).unwrap().contains("subtype 0"));
        // Same vendor but not the AWDL type must not count as AWDL.
        action[28] = 9;
        assert!(f.observe(&action).is_none());
        action.truncate(28);
        assert!(f.observe(&action).is_none());

        let mut ack = frame(0xd4, AWDL, PEER, AWDL_BSSID);
        ack.truncate(10); // ACKs have no source address.
        assert!(f.observe(&ack).unwrap().contains("ack to guest awdl"));
        assert!(f.observe(&ack).is_none());
        ack[4..10].copy_from_slice(&STA);
        assert!(f.observe(&ack).unwrap().contains("ack to guest station"));
        ack[4..10].copy_from_slice(&PEER);
        assert!(f.observe(&ack).is_none());
        ack.truncate(9);
        assert!(f.observe(&ack).is_none());
        assert!(f.diagnoses().contains("ack to guest awdl=2"));
        assert!(f.diagnoses().contains("awdl action group subtype 3"));
    }

    #[test]
    fn hide_infra_withholds_real_access_points_and_leaves_awdl_alone() {
        // Default, off: a neighbour's beacon reaches the guest, as it always has.
        let mut plain = filter();
        assert!(plain.rx(&frame(0x80, BCAST, REAL_AP, REAL_AP)));
        assert_eq!(plain.hidden_infra(), 0);

        let mut f = Filter::new(Some(HOST), true);
        f.set_station(STA);
        // A real access point's discovery, broadcast or unicast to the guest: withheld,
        // so the guest never learns of the network to join it.
        assert!(!f.rx(&frame(0x80, BCAST, REAL_AP, REAL_AP))); // beacon
        assert!(!f.rx(&frame(0x50, BCAST, REAL_AP, REAL_AP))); // probe response
        assert!(!f.rx(&frame(0x50, STA, REAL_AP, REAL_AP))); // probe response to the guest
        // AWDL's own BSSID and an AWDL peer's randomised address are not a neighbour's
        // network: their discovery reaches the guest.
        assert!(f.rx(&frame(0x80, BCAST, AWDL_BSSID, AWDL_BSSID)));
        assert!(f.rx(&frame(0x50, BCAST, AWDL_BSSID, AWDL_BSSID)));
        assert!(f.rx(&frame(0x80, BCAST, PEER, PEER)));
        // Action frames are not discovery: they pass whatever their BSSID.
        assert!(f.rx(&frame(0xd0, BCAST, REAL_AP, AWDL_BSSID)));
        assert_eq!(f.hidden_infra(), 3);
    }
}
