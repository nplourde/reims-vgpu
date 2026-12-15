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

/// AWDL's fixed BSSID: every AWDL data frame carries it as address 3.
pub const AWDL_BSSID: [u8; 6] = [0x00, 0x25, 0x00, 0xff, 0x94, 0x73];

/// How many guest addresses are remembered: the station MAC plus a few AWDL rotations.
const MAX_GUEST_ADDRS: usize = 8;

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

impl Filter {
    pub fn new(host: Option<[u8; 6]>) -> Self {
        Self {
            host,
            ..Default::default()
        }
    }

    /// The station MAC the device registered (SET_MAC).
    pub fn set_station(&mut self, mac: [u8; 6]) {
        self.station = Some(mac);
    }

    fn is_guest(&self, a: &[u8; 6]) -> bool {
        self.station.as_ref() == Some(a) || self.learned.contains(a)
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
        if ty == TYPE_MGMT && MGMT_REFUSED.contains(&sub) {
            return Err(Refused::Subtype(sub));
        }
        let ta = addr(frame, 10).ok_or(Refused::Short)?;
        let allowed =
            !is_group(&ta) && self.host != Some(ta) && (self.station == Some(ta) || is_local(&ta));
        if !allowed {
            return Err(Refused::Transmitter);
        }
        self.learn(ta);
        Ok(())
    }

    /// Whether a frame heard on the air is the guest's to see: unicast to one of its
    /// addresses; group-addressed management (beacons, probe responses, AWDL's action
    /// frames); group-addressed AWDL data. Not the host card's own traffic, nor the guest's
    /// own frames echoing back, nor anyone else's unicast or data.
    pub fn rx(&self, frame: &[u8]) -> bool {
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
        if !is_group(&ra) {
            return self.is_guest(&ra);
        }
        match ty {
            TYPE_MGMT => true,
            TYPE_DATA => addr(frame, 16) == Some(AWDL_BSSID),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STA: [u8; 6] = [0x52, 0x54, 0x00, 0x11, 0x22, 0x33];
    const AWDL: [u8; 6] = [0x6a, 0x01, 0x02, 0x03, 0x04, 0x05];
    const HOST: [u8; 6] = [0x38, 0xd5, 0x7a, 0x2f, 0x5f, 0x93];
    const PEER: [u8; 6] = [0x7e, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
    const BCAST: [u8; 6] = [0xff; 6];
    const NEIGHBOUR: [u8; 6] = [0x00, 0x1b, 0x63, 0x01, 0x02, 0x03];

    fn frame(fc: u8, a1: [u8; 6], a2: [u8; 6], a3: [u8; 6]) -> Vec<u8> {
        let mut f = vec![0u8; 24];
        f[0] = fc;
        f[4..10].copy_from_slice(&a1);
        f[10..16].copy_from_slice(&a2);
        f[16..22].copy_from_slice(&a3);
        f
    }

    fn filter() -> Filter {
        let mut f = Filter::new(Some(HOST));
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
}
