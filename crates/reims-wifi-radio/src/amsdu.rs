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
//! Only the AWDL data class is split: QoS Data frames with ToDS/FromDS
//! clear, the fixed AWDL BSSID, un-fragmented, unprotected, without the
//! HT Control field, carrying the A-MSDU-present bit. Anything else is
//! delivered as received, and an aggregate of the class that does not
//! parse cleanly is refused whole, never partially delivered.
//!
//! Splits keep the outer header's sequence control. The PV receive path
//! is a copy pump (`pv_rx_drain`, see `guest/prebuilt-wlan/sources.toml`)
//! with no duplicate suppression, so identical sequence numbers reach
//! the guest as distinct frames; no numbering scheme is invented here.

use crate::filter::AWDL_BSSID;

/// The largest A-MSDU an 802.11 sender may build (802.11-2020: the
/// A-MSDU MPDU maximum).
const MAX_AMSDU: usize = 7776;

/// A subframe's type/number byte: type 1 (AWDL), number 0 (data).
const AWDL_SUBFRAME: u8 = 0x10;

/// 24-byte MAC header plus the QoS Control byte: where the payload starts.
const HEADER_LEN: usize = 25;

/// What one received frame is, for the receive path.
pub enum Aggregate {
    /// Not an A-MSDU of the class we split: deliver as received.
    Plain,
    /// A valid A-MSDU, split into ordinary data frames.
    Split(Vec<Vec<u8>>),
    /// An A-MSDU of the class that must not be delivered: refused whole.
    Reject,
}

/// De-aggregates one frame. An A-MSDU's payload is a sequence of
/// subframes, each a 2-octet little-endian length (covering the 6-octet
/// destination, 6-octet source, type/number byte and data that follow),
/// padded between subframes to a 4-octet boundary from the payload's
/// start. The whole aggregate is validated before any subframe is
/// produced; a length overrun, a truncated frame, a non-AWDL subframe
/// type, or a subframe without data refuses the aggregate. Each output
/// keeps the outer header, with the subframe's addresses in Addr1/Addr2,
/// the A-MSDU-present and Retry bits cleared, and the subframe's data
/// verbatim.
pub fn deaggregate(frame: &[u8]) -> Aggregate {
    let Some(&fc0) = frame.first() else {
        return Aggregate::Plain;
    };
    // Only QoS Data frames carry the A-MSDU-present bit.
    if (fc0 >> 2) & 0x3 != 2 || fc0 >> 4 != 0x8 {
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
    if fc1 & 0x02 != 0 {
        return Aggregate::Plain;
    }
    let Some(&qos) = frame.get(24) else {
        return Aggregate::Plain;
    };
    if qos & 0x80 == 0 {
        return Aggregate::Plain;
    }
    // From here the frame claims to be an A-MSDU of the class we split;
    // anything wrong refuses the whole thing.
    if fc1 & 0x20 != 0 || fc1 & 0x80 != 0 {
        // Protected (encrypted) payloads are never split, and the HT
        // Control field would move the payload past the QoS Control byte.
        return Aggregate::Reject;
    }
    if frame.len() > MAX_AMSDU || frame.get(16..22) != Some(&AWDL_BSSID[..]) {
        return Aggregate::Reject;
    }
    let mut out = Vec::new();
    let mut pos = HEADER_LEN;
    loop {
        if pos == frame.len() {
            break;
        }
        if frame.len() - pos < 2 {
            return Aggregate::Reject; // truncated length field
        }
        let len = u16::from_le_bytes([frame[pos], frame[pos + 1]]) as usize;
        if len < 14 {
            return Aggregate::Reject; // DA, SA, type/number, and at least one data byte
        }
        let Some(end) = pos
            .checked_add(2)
            .and_then(|p| p.checked_add(len))
            .filter(|&end| end <= frame.len())
        else {
            return Aggregate::Reject; // length overruns the aggregate
        };
        if frame[pos + 14] != AWDL_SUBFRAME {
            return Aggregate::Reject; // not an AWDL data subframe
        }
        let mut f = Vec::with_capacity(HEADER_LEN + (len - 13));
        f.extend_from_slice(&frame[..HEADER_LEN]);
        f[1] &= !0x04; // Retry: the outputs are fresh deliveries
        f[4..10].copy_from_slice(&frame[pos + 2..pos + 8]);
        f[10..16].copy_from_slice(&frame[pos + 8..pos + 14]);
        f[24] &= !0x80; // A-MSDU-present
        f.extend_from_slice(&frame[pos + 15..end]);
        out.push(f);
        // Advance past the padding to the next 4-octet boundary from the
        // payload's start. If that lands past the frame, only final
        // padding can remain (fewer bytes than the padding itself).
        let rel = end - HEADER_LEN;
        let next = end + (4 - (rel % 4)) % 4;
        if next >= frame.len() {
            break;
        }
        pos = next;
    }
    if out.is_empty() {
        return Aggregate::Reject; // an aggregate with no subframes
    }
    Aggregate::Split(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DA: [u8; 6] = [0x6a, 0x01, 0x02, 0x03, 0x04, 0x05];
    const SA: [u8; 6] = [0x7e, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
    const DA2: [u8; 6] = [0x6a, 0x01, 0x02, 0x03, 0x04, 0x06];
    const SA2: [u8; 6] = [0x7e, 0xaa, 0xbb, 0xcc, 0xdd, 0xef];

    /// Deterministic payload bytes, built from scratch for the tests.
    fn payload(n: usize, seed: u8) -> Vec<u8> {
        (0..n).map(|i| seed.wrapping_add(i as u8)).collect()
    }

    /// One subframe: length, DA, SA, type/number, data.
    fn subframe(da: &[u8; 6], sa: &[u8; 6], data: &[u8]) -> Vec<u8> {
        let mut f = Vec::with_capacity(15 + data.len());
        f.extend_from_slice(&((13 + data.len()) as u16).to_le_bytes());
        f.extend_from_slice(da);
        f.extend_from_slice(sa);
        f.push(AWDL_SUBFRAME);
        f.extend_from_slice(data);
        f
    }

    /// An A-MSDU around the given subframes, padded between them to the
    /// 4-octet boundary from the payload's start, with `qos` as the QoS
    /// Control byte and `fc1` as the second frame-control byte.
    fn aggregate(subframes: &[Vec<u8>], qos: u8, fc1: u8) -> Vec<u8> {
        let mut f = vec![0u8; HEADER_LEN];
        f[0] = 0x88; // QoS Data
        f[1] = fc1;
        f[4..10].copy_from_slice(&DA);
        f[10..16].copy_from_slice(&SA);
        f[16..22].copy_from_slice(&AWDL_BSSID);
        f[22..24].copy_from_slice(&0x0100u16.to_le_bytes()); // sequence 1
        f[24] = qos;
        for sf in subframes {
            f.extend_from_slice(sf);
            let rel = f.len() - HEADER_LEN;
            f.extend(std::iter::repeat_n(0, (4 - (rel % 4)) % 4));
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
        let d1 = payload(1293, 0x11);
        let d2 = payload(1293, 0x22);
        let frame = aggregate(
            &[subframe(&DA, &SA, &d1), subframe(&DA2, &SA2, &d2)],
            0x80,
            0x00,
        );
        assert_eq!(frame.len(), 2641);
        let out = split(&frame);
        assert_eq!(out.len(), 2);
        assert_eq!(&out[0][HEADER_LEN..], &d1[..]);
        assert_eq!(&out[1][HEADER_LEN..], &d2[..]);
        assert_eq!(&out[0][4..10], &DA[..]);
        assert_eq!(&out[0][10..16], &SA[..]);
        assert_eq!(&out[1][4..10], &DA2[..]);
        assert_eq!(&out[1][10..16], &SA2[..]);
        assert_eq!(&out[0][16..22], &AWDL_BSSID[..]);
        assert_eq!(out[0][24], 0x00); // A-MSDU-present cleared
        assert_eq!(&out[1][22..24], &0x0100u16.to_le_bytes()); // sequence kept
        assert!(out.iter().all(|f| f.len() <= 2048), "fits the kext slot");
    }

    #[test]
    fn one_subframe_splits_and_tid_is_preserved() {
        let d = payload(64, 0x33);
        let out = split(&aggregate(&[subframe(&DA, &SA, &d)], 0x82, 0x00));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0][24], 0x02); // TID kept, A-MSDU bit cleared
        assert_eq!(&out[0][HEADER_LEN..], &d[..]);
    }

    #[test]
    fn many_subframes_split_in_order_with_padding() {
        // Data sizes chosen so the padding between subframes is 0, 3, 2
        // and 1 bytes respectively.
        let sizes = [1293usize, 1294, 1295, 1296, 12];
        let datas: Vec<Vec<u8>> = sizes
            .iter()
            .enumerate()
            .map(|(i, &n)| payload(n, (i as u8).wrapping_mul(0x40)))
            .collect();
        let subs: Vec<Vec<u8>> = datas.iter().map(|d| subframe(&DA, &SA, d)).collect();
        let out = split(&aggregate(&subs, 0x80, 0x00));
        assert_eq!(out.len(), sizes.len());
        for (f, d) in out.iter().zip(&datas) {
            assert_eq!(&f[HEADER_LEN..], &d[..]);
        }
    }

    #[test]
    fn retry_is_cleared_and_sequence_is_kept() {
        let d = payload(32, 0x44);
        let mut frame = aggregate(&[subframe(&DA, &SA, &d)], 0x80, 0x04); // Retry
        frame[22..24].copy_from_slice(&0x1234u16.to_le_bytes());
        let out = split(&frame);
        assert_eq!(out[0][1] & 0x04, 0);
        assert_eq!(&out[0][22..24], &0x1234u16.to_le_bytes());
    }

    #[test]
    fn frames_that_are_not_awdl_aggregates_pass_through() {
        // QoS Data without the A-MSDU bit, non-QoS Data, ToDS set,
        // fragmented: delivered as received, never split or refused.
        let mut plain = aggregate(&[subframe(&DA, &SA, &payload(16, 1))], 0x00, 0x00);
        assert!(matches!(deaggregate(&plain), Aggregate::Plain));
        plain[0] = 0x08; // Data, not QoS Data
        assert!(matches!(deaggregate(&plain), Aggregate::Plain));
        let to_ds = aggregate(&[subframe(&DA, &SA, &payload(16, 1))], 0x80, 0x01);
        assert!(matches!(deaggregate(&to_ds), Aggregate::Plain));
        let frag = aggregate(&[subframe(&DA, &SA, &payload(16, 1))], 0x80, 0x02);
        assert!(matches!(deaggregate(&frag), Aggregate::Plain));
    }

    #[test]
    fn non_awdl_bssid_or_encrypted_or_htc_is_refused() {
        let mut foreign = aggregate(&[subframe(&DA, &SA, &payload(16, 1))], 0x80, 0x00);
        foreign[16..22].copy_from_slice(&[0x00, 0x1b, 0x63, 0x01, 0x02, 0x03]);
        assert!(matches!(deaggregate(&foreign), Aggregate::Reject));
        let encrypted = aggregate(&[subframe(&DA, &SA, &payload(16, 1))], 0x80, 0x20);
        assert!(matches!(deaggregate(&encrypted), Aggregate::Reject));
        let htc = aggregate(&[subframe(&DA, &SA, &payload(16, 1))], 0x80, 0x80);
        assert!(matches!(deaggregate(&htc), Aggregate::Reject));
    }

    #[test]
    fn a_malformed_later_subframe_refuses_the_whole_aggregate() {
        // A valid first subframe, then a second whose length overruns.
        let mut frame = aggregate(&[subframe(&DA, &SA, &payload(16, 1))], 0x80, 0x00);
        frame.extend_from_slice(&[0x00, 0x10]); // claims 4096 bytes
        assert!(matches!(deaggregate(&frame), Aggregate::Reject));
        // A valid first subframe, then a second of a non-AWDL type.
        let mut bad = subframe(&DA, &SA, &payload(16, 2));
        bad[14] = 0x30; // type 3 (IP), not AWDL
        let frame = aggregate(&[subframe(&DA, &SA, &payload(16, 1)), bad], 0x80, 0x00);
        assert!(matches!(deaggregate(&frame), Aggregate::Reject));
        // A subframe with no data bytes.
        let mut empty = subframe(&DA, &SA, &[]);
        empty[0..2].copy_from_slice(&13u16.to_le_bytes());
        let frame = aggregate(&[empty], 0x80, 0x00);
        assert!(matches!(deaggregate(&frame), Aggregate::Reject));
    }

    #[test]
    fn trailing_padding_and_empty_aggregate() {
        // Final padding of up to 3 bytes after the last subframe is
        // accepted, whatever the subframe's own alignment.
        for pad in 1..=3 {
            let mut frame = vec![0u8; HEADER_LEN];
            frame[0] = 0x88;
            frame[16..22].copy_from_slice(&AWDL_BSSID);
            frame[24] = 0x80;
            frame.extend_from_slice(&subframe(&DA, &SA, &payload(14, 1))); // L=27, unaligned
            frame.extend(std::iter::repeat_n(0, pad));
            assert_eq!(split(&frame).len(), 1, "pad {pad}");
        }
        // A lone byte after an aligned subframe is not padding: it is a
        // truncated length field.
        let mut frame = aggregate(&[subframe(&DA, &SA, &payload(13, 1))], 0x80, 0x00);
        frame.push(0x00);
        assert!(matches!(deaggregate(&frame), Aggregate::Reject));
        // The A-MSDU bit with no payload at all.
        let mut frame = vec![0u8; HEADER_LEN];
        frame[0] = 0x88;
        frame[16..22].copy_from_slice(&AWDL_BSSID);
        frame[24] = 0x80;
        assert!(matches!(deaggregate(&frame), Aggregate::Reject));
    }

    #[test]
    fn oversized_aggregate_is_refused() {
        let mut frame = aggregate(&[subframe(&DA, &SA, &payload(100, 1))], 0x80, 0x00);
        frame.resize(MAX_AMSDU + 1, 0);
        assert!(matches!(deaggregate(&frame), Aggregate::Reject));
    }
}
