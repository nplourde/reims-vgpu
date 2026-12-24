//! Splitting AWDL A-MSDUs on the receive path.
//!
//! The phone sends AWDL data as A-MSDUs: one MPDU carrying several MSDUs
//! (measured: 2,641-byte aggregates, two 1,293-byte subframes). The guest
//! side cannot take them. The QEMU device drops any frame longer than the
//! descriptor's capacity (the kext's `PV_FRAME_MAX`, 2048), and the wire
//! batching caps frames at [`crate::wire::MAX_FRAME`] (2352). The radio
//! ACKs the aggregate before either limit sees it, so the guest never
//! learns of the loss. Splitting in the helper — the one place that sees
//! the whole aggregate before the limits — turns one aggregate into
//! ordinary data frames that fit both, preserving each subframe's
//! addressing and payload exactly.
//!
//! The subframe walk mirrors the guest's decoder
//! (`guest/prebuilt-wlan`'s `AWDLDataFrames.hpp`): a QoS Data frame with
//! the A-MSDU-present bit whose payload is a sequence of Ethernet-style
//! subframes — 6-octet destination, 6-octet source, a big-endian
//! payload length, then the AWDL LLC and IPv6 payload — padded between
//! subframes to a 4-octet boundary from the subframe's start. Only the
//! AWDL data class is split: ToDS/FromDS clear, the fixed AWDL BSSID,
//! un-fragmented, unprotected, without the HT Control field, fragment
//! number zero. Anything else is delivered as received, and an
//! aggregate of the class that does not parse cleanly is refused whole,
//! never partially delivered.
//!
//! Splits keep the outer header's sequence control. The PV receive path
//! is a copy pump (`pv_rx_drain`, see `guest/prebuilt-wlan/sources.toml`)
//! with no duplicate suppression, so identical sequence numbers reach
//! the guest as distinct frames; no numbering scheme is invented here.

use crate::filter::AWDL_BSSID;

/// The largest A-MSDU an AWDL sender may build (the guest decoder's
/// `dataMPDUMax`, the VHT MPDU maximum).
const MAX_AMSDU: usize = 11454;

/// 24-byte MAC header plus the 2-octet QoS Control field: where the
/// payload starts.
const HEADER_LEN: usize = 26;

/// The LLC the AWDL data payload starts with (see
/// `AWDLDataPayload.hpp`): DSAP, SSAP, control, OUI, Ethertype 0x86dd.
const LLC_PREFIX: [u8; 8] = [0xaa, 0xaa, 0x03, 0x00, 0x17, 0xf2, 0x08, 0x00];
const LLC_TYPE: u16 = 0x0403;

/// The 8-octet outer data header some senders put before the LLC: an
/// empty OUI, then a big-endian length of everything after it.
const OUTER_HEADER: [u8; 6] = [0xaa, 0xaa, 0x03, 0x00, 0x00, 0x00];

/// Why an aggregate of the class was refused, for the stats line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    /// Protected, HT Control, or a non-zero fragment number.
    Unsupported,
    /// Not the AWDL BSSID, or longer than the VHT MPDU maximum.
    NotAwdl,
    /// A subframe does not parse: length overrun, bad padding, a
    /// source that is not the transmitter, an LLC-looking destination,
    /// or a payload that is not AWDL LLC over IPv6.
    Malformed,
}

/// What one received frame is, for the receive path.
pub enum Aggregate {
    /// Not an A-MSDU of the class we split: deliver as received.
    Plain,
    /// A valid A-MSDU, split into ordinary data frames.
    Split(Vec<Vec<u8>>),
    /// An A-MSDU of the class that must not be delivered: refused whole.
    Reject(RejectReason),
}

/// De-aggregates one frame. The whole aggregate is validated before any
/// subframe is produced. Each output keeps the outer header, with the
/// subframe's addresses in Addr1/Addr2, the A-MSDU-present and Retry
/// bits cleared, and the subframe's payload (LLC and IPv6) verbatim.
pub fn deaggregate(frame: &[u8]) -> Aggregate {
    let Some(&fc0) = frame.first() else {
        return Aggregate::Plain;
    };
    // Only QoS Data frames carry the A-MSDU-present bit.
    if fc0 != 0x88 {
        return Aggregate::Plain;
    }
    let Some(&fc1) = frame.get(1) else {
        return Aggregate::Plain;
    };
    // AWDL's addressing: Addr1 the destination, Addr2 the source, Addr3
    // the BSSID. Any other ToDS/FromDS pairing maps the subframe
    // addresses differently, so those are not split here.
    if fc1 & 0x03 != 0 {
        return Aggregate::Plain;
    }
    // A fragmented aggregate cannot be split safely.
    if fc1 & 0x04 != 0 {
        return Aggregate::Reject(RejectReason::Unsupported);
    }
    let Some(&qos) = frame.get(24) else {
        return Aggregate::Plain;
    };
    if qos & 0x80 == 0 {
        return Aggregate::Plain;
    }
    // From here the frame claims to be an A-MSDU of the class we split;
    // anything wrong refuses the whole thing.
    if fc1 & 0x20 != 0 || fc1 & 0x80 != 0 || frame.get(22).is_some_and(|b| b & 0x0f != 0) {
        // Protected (encrypted) payloads are never split, and the HT
        // Control field would move the payload past the QoS Control.
        return Aggregate::Reject(RejectReason::Unsupported);
    }
    if frame.len() > MAX_AMSDU || frame.get(16..22) != Some(&AWDL_BSSID[..]) {
        return Aggregate::Reject(RejectReason::NotAwdl);
    }
    let mut out = Vec::new();
    let mut pos = HEADER_LEN;
    loop {
        if pos == frame.len() {
            break;
        }
        if frame.len() - pos < 14 {
            return Aggregate::Reject(RejectReason::Malformed); // truncated subframe header
        }
        let payload = u16::from_be_bytes([frame[pos + 12], frame[pos + 13]]) as usize;
        let Some(end) = pos
            .checked_add(14)
            .and_then(|p| p.checked_add(payload))
            .filter(|&end| end <= frame.len())
        else {
            return Aggregate::Reject(RejectReason::Malformed); // length overruns the aggregate
        };
        // The subframe's source is the transmitter, and its destination
        // is a real address, not an LLC header disguised as one.
        if frame[pos + 6..pos + 12] != frame[10..16]
            || frame[pos..pos + 6] == OUTER_HEADER
            || frame[pos..pos + 6].iter().all(|&b| b == 0)
        {
            return Aggregate::Reject(RejectReason::Malformed);
        }
        let body = &frame[pos + 14..end];
        if !valid_awdl_payload(body) {
            return Aggregate::Reject(RejectReason::Malformed);
        }
        let mut f = Vec::with_capacity(HEADER_LEN + body.len());
        f.extend_from_slice(&frame[..HEADER_LEN]);
        f[1] &= !0x08; // Retry: the outputs are fresh deliveries
        f[4..10].copy_from_slice(&frame[pos..pos + 6]);
        f[10..16].copy_from_slice(&frame[pos + 6..pos + 12]);
        f[24] &= !0x80; // A-MSDU-present
        f.extend_from_slice(body);
        out.push(f);
        if end == frame.len() {
            break;
        }
        // Padding follows each non-final subframe, aligned relative to
        // the subframe's 14-octet Ethernet header. A tail that cannot
        // hold another subframe is not padding.
        let next = end + (4 - ((14 + payload) % 4)) % 4;
        if next >= frame.len() {
            return Aggregate::Reject(RejectReason::Malformed);
        }
        pos = next;
    }
    if out.is_empty() {
        return Aggregate::Reject(RejectReason::Malformed); // an aggregate with no subframes
    }
    Aggregate::Split(out)
}

/// Whether a subframe's payload is AWDL LLC over IPv6, as the guest
/// decoder requires: the optional outer data header, the LLC prefix,
/// type 0x0403, the 0x86dd Ethertype, and an IPv6 header whose length
/// field agrees with the payload.
fn valid_awdl_payload(mut body: &[u8]) -> bool {
    if body.len() >= 8 && body[..6] == OUTER_HEADER {
        if u16::from_be_bytes([body[6], body[7]]) as usize != body.len() - 8 {
            return false;
        }
        body = &body[8..];
    }
    if body.len() < 16 || body[..8] != LLC_PREFIX {
        return false;
    }
    // The LLC type and group fields are little-endian on the wire,
    // as the guest decoder's read16 reads them.
    if u16::from_le_bytes([body[8], body[9]]) != LLC_TYPE
        || u16::from_le_bytes([body[12], body[13]]) != 0
        || body[14] != 0x86
        || body[15] != 0xdd
    {
        return false;
    }
    let ip = &body[16..];
    ip.len() >= 40
        && ip.len() <= 1500
        && ip[0] >> 4 == 6
        && u16::from_be_bytes([ip[4], ip[5]]) as usize == ip.len() - 40
}

#[cfg(test)]
mod tests {
    use super::*;

    const DA: [u8; 6] = [0x6a, 0x01, 0x02, 0x03, 0x04, 0x05];
    const SA: [u8; 6] = [0x7e, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
    const DA2: [u8; 6] = [0x6a, 0x01, 0x02, 0x03, 0x04, 0x06];

    /// A deterministic IPv6 packet of `n` bytes: version 6, length
    /// field agreeing, fixed addresses.
    fn ipv6(n: usize, seed: u8) -> Vec<u8> {
        assert!(n >= 40);
        let mut p = vec![seed; n];
        p[0] = 0x60;
        p[4..6].copy_from_slice(&((n - 40) as u16).to_be_bytes());
        p[6] = 59; // no next header
        p[7] = 64; // hop limit
        p[8..24].copy_from_slice(&[0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        p[24..40].copy_from_slice(&[0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]);
        p
    }

    /// The AWDL data payload: LLC prefix, type, sequence, Ethertype,
    /// then the IPv6 packet.
    fn awdl_payload(ip: &[u8]) -> Vec<u8> {
        let mut p = Vec::with_capacity(16 + ip.len());
        p.extend_from_slice(&LLC_PREFIX);
        p.extend_from_slice(&LLC_TYPE.to_le_bytes());
        p.extend_from_slice(&0x0000u16.to_be_bytes()); // sequence
        p.extend_from_slice(&0x0000u16.to_be_bytes()); // group
        p.extend_from_slice(&[0x86, 0xdd]);
        p.extend_from_slice(ip);
        p
    }

    /// One subframe: DA, SA, big-endian payload length, payload.
    fn subframe(da: &[u8; 6], sa: &[u8; 6], payload: &[u8]) -> Vec<u8> {
        let mut f = Vec::with_capacity(14 + payload.len());
        f.extend_from_slice(da);
        f.extend_from_slice(sa);
        f.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        f.extend_from_slice(payload);
        f
    }

    /// An A-MSDU around the given subframes, padded between them to the
    /// 4-octet boundary from each subframe's start, with `qos` as the
    /// QoS Control low byte and `fc1` as the second frame-control byte.
    fn aggregate(subframes: &[Vec<u8>], qos: u8, fc1: u8) -> Vec<u8> {
        let mut f = vec![0u8; HEADER_LEN];
        f[0] = 0x88; // QoS Data
        f[1] = fc1;
        f[4..10].copy_from_slice(&DA);
        f[10..16].copy_from_slice(&SA);
        f[16..22].copy_from_slice(&AWDL_BSSID);
        f[22..24].copy_from_slice(&0x0100u16.to_le_bytes()); // sequence 1
        f[24] = qos;
        for (i, sf) in subframes.iter().enumerate() {
            f.extend_from_slice(sf);
            if i + 1 < subframes.len() {
                let rel = sf.len();
                f.extend(std::iter::repeat_n(0, (4 - (rel % 4)) % 4));
            }
        }
        f
    }

    fn split(frame: &[u8]) -> Vec<Vec<u8>> {
        match deaggregate(frame) {
            Aggregate::Split(out) => out,
            _ => panic!("not split"),
        }
    }

    #[test]
    fn two_full_sized_subframes_split_unchanged() {
        // The measured phone shape, constructed from scratch: two
        // 1,293-byte subframes in a 2,641-byte aggregate.
        let p1 = awdl_payload(&ipv6(1277, 0x11));
        let p2 = awdl_payload(&ipv6(1277, 0x22));
        let frame = aggregate(
            &[subframe(&DA, &SA, &p1), subframe(&DA2, &SA, &p2)],
            0x80,
            0x00,
        );
        assert_eq!(frame.len(), 2641);
        let out = split(&frame);
        assert_eq!(out.len(), 2);
        assert_eq!(&out[0][HEADER_LEN..], &p1[..]);
        assert_eq!(&out[1][HEADER_LEN..], &p2[..]);
        assert_eq!(&out[0][4..10], &DA[..]);
        assert_eq!(&out[0][10..16], &SA[..]);
        assert_eq!(&out[1][4..10], &DA2[..]);
        assert_eq!(&out[1][10..16], &SA[..]);
        assert_eq!(&out[0][16..22], &AWDL_BSSID[..]);
        assert_eq!(out[0][24], 0x00); // A-MSDU-present cleared
        assert_eq!(&out[1][22..24], &0x0100u16.to_le_bytes()); // sequence kept
        assert!(out.iter().all(|f| f.len() <= 2048), "fits the kext slot");
    }

    #[test]
    fn one_subframe_splits_and_tid_is_preserved() {
        let p = awdl_payload(&ipv6(48, 0x33));
        let out = split(&aggregate(&[subframe(&DA, &SA, &p)], 0x82, 0x00));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0][24], 0x02); // TID kept, A-MSDU bit cleared
        assert_eq!(&out[0][HEADER_LEN..], &p[..]);
    }

    #[test]
    fn many_subframes_split_in_order_with_padding() {
        // Payload sizes chosen so the padding between subframes is 0, 3,
        // 2 and 1 bytes respectively (subframe length 14 + payload).
        let sizes = [1280usize, 1281, 1282, 1283, 40];
        let payloads: Vec<Vec<u8>> = sizes
            .iter()
            .enumerate()
            .map(|(i, &n)| awdl_payload(&ipv6(n, (i as u8).wrapping_mul(0x40))))
            .collect();
        let subs: Vec<Vec<u8>> = payloads.iter().map(|p| subframe(&DA, &SA, p)).collect();
        let out = split(&aggregate(&subs, 0x80, 0x00));
        assert_eq!(out.len(), sizes.len());
        for (f, p) in out.iter().zip(&payloads) {
            assert_eq!(&f[HEADER_LEN..], &p[..]);
        }
    }

    #[test]
    fn retry_is_cleared_and_sequence_is_kept() {
        let p = awdl_payload(&ipv6(40, 0x44));
        let mut frame = aggregate(&[subframe(&DA, &SA, &p)], 0x80, 0x08); // Retry
        frame[22..24].copy_from_slice(&0x1230u16.to_le_bytes()); // fragment 0
        let out = split(&frame);
        assert_eq!(out[0][1] & 0x08, 0);
        assert_eq!(&out[0][22..24], &0x1230u16.to_le_bytes());
    }

    #[test]
    fn frames_that_are_not_awdl_aggregates_pass_through() {
        // QoS Data without the A-MSDU bit, non-QoS Data, ToDS set:
        // delivered as received, never split or refused.
        let plain = aggregate(
            &[subframe(&DA, &SA, &awdl_payload(&ipv6(40, 1)))],
            0x00,
            0x00,
        );
        assert!(matches!(deaggregate(&plain), Aggregate::Plain));
        let mut plain = aggregate(
            &[subframe(&DA, &SA, &awdl_payload(&ipv6(40, 1)))],
            0x80,
            0x00,
        );
        plain[0] = 0x08; // Data, not QoS Data
        assert!(matches!(deaggregate(&plain), Aggregate::Plain));
        let to_ds = aggregate(
            &[subframe(&DA, &SA, &awdl_payload(&ipv6(40, 1)))],
            0x80,
            0x01,
        );
        assert!(matches!(deaggregate(&to_ds), Aggregate::Plain));
    }

    #[test]
    fn encrypted_htc_fragmented_or_foreign_is_refused() {
        let encrypted = aggregate(
            &[subframe(&DA, &SA, &awdl_payload(&ipv6(40, 1)))],
            0x80,
            0x20,
        );
        assert!(matches!(
            deaggregate(&encrypted),
            Aggregate::Reject(RejectReason::Unsupported)
        ));
        let htc = aggregate(
            &[subframe(&DA, &SA, &awdl_payload(&ipv6(40, 1)))],
            0x80,
            0x80,
        );
        assert!(matches!(
            deaggregate(&htc),
            Aggregate::Reject(RejectReason::Unsupported)
        ));
        let frag = aggregate(
            &[subframe(&DA, &SA, &awdl_payload(&ipv6(40, 1)))],
            0x80,
            0x04,
        );
        assert!(matches!(
            deaggregate(&frag),
            Aggregate::Reject(RejectReason::Unsupported)
        ));
        let mut foreign = aggregate(
            &[subframe(&DA, &SA, &awdl_payload(&ipv6(40, 1)))],
            0x80,
            0x00,
        );
        foreign[16..22].copy_from_slice(&[0x00, 0x1b, 0x63, 0x01, 0x02, 0x03]);
        assert!(matches!(
            deaggregate(&foreign),
            Aggregate::Reject(RejectReason::NotAwdl)
        ));
        let mut oversized = aggregate(
            &[subframe(&DA, &SA, &awdl_payload(&ipv6(40, 1)))],
            0x80,
            0x00,
        );
        oversized.resize(MAX_AMSDU + 1, 0);
        assert!(matches!(
            deaggregate(&oversized),
            Aggregate::Reject(RejectReason::NotAwdl)
        ));
    }

    #[test]
    fn a_malformed_later_subframe_refuses_the_whole_aggregate() {
        // A valid first subframe, then a second whose length overruns.
        let mut frame = aggregate(
            &[subframe(&DA, &SA, &awdl_payload(&ipv6(40, 1)))],
            0x80,
            0x00,
        );
        frame.extend_from_slice(&[0x00, 0x10, 0x00, 0x10]); // truncated header
        assert!(matches!(
            deaggregate(&frame),
            Aggregate::Reject(RejectReason::Malformed)
        ));
        // A valid first subframe, then a second from another source.
        let frame = aggregate(
            &[
                subframe(&DA, &SA, &awdl_payload(&ipv6(40, 1))),
                subframe(
                    &DA,
                    &[0x7e, 0xaa, 0xbb, 0xcc, 0xdd, 0xef],
                    &awdl_payload(&ipv6(40, 2)),
                ),
            ],
            0x80,
            0x00,
        );
        assert!(matches!(
            deaggregate(&frame),
            Aggregate::Reject(RejectReason::Malformed)
        ));
        // A subframe whose payload is not AWDL LLC over IPv6.
        let mut bad = awdl_payload(&ipv6(40, 3));
        bad[14] = 0x08; // wrong Ethertype
        let frame = aggregate(&[subframe(&DA, &SA, &bad)], 0x80, 0x00);
        assert!(matches!(
            deaggregate(&frame),
            Aggregate::Reject(RejectReason::Malformed)
        ));
        // An aggregate with no subframes at all.
        let mut frame = vec![0u8; HEADER_LEN];
        frame[0] = 0x88;
        frame[16..22].copy_from_slice(&AWDL_BSSID);
        frame[24] = 0x80;
        assert!(matches!(
            deaggregate(&frame),
            Aggregate::Reject(RejectReason::Malformed)
        ));
    }

    #[test]
    fn outer_data_header_subframes_split() {
        // Some senders put an 8-octet outer data header before the LLC.
        let mut p = vec![0xaa, 0xaa, 0x03, 0x00, 0x00, 0x00];
        let inner = awdl_payload(&ipv6(40, 0x55));
        p.extend_from_slice(&((inner.len()) as u16).to_be_bytes());
        p.extend_from_slice(&inner);
        let out = split(&aggregate(&[subframe(&DA, &SA, &p)], 0x80, 0x00));
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][HEADER_LEN..], &p[..]);
    }
}
