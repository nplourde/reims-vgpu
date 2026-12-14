//! The wire protocol between the helper and QEMU's `reims-wlan-pci` device.
//!
//! Transport: one `AF_UNIX` `SOCK_SEQPACKET` socket per VM, at
//! `/run/user/UID/reims-wifi-<vm>.sock`. SEQPACKET keeps message boundaries, so every
//! `send` is one whole message and every `recv` yields one whole message; there is no
//! stream framing to reassemble. QEMU connects as the client; the helper listens.
//!
//! Every message starts with a fixed [`MsgType`] tag byte, then a little-endian body.
//! The tag is one byte, not a four-byte magic, because a SEQPACKET message is already
//! self-delimiting and we trust the peer (same host, our own socket); the byte costs
//! nothing and keeps the frame path one memcpy.
//!
//! Frames carry no radiotap: the helper owns the radio's per-frame metadata (rate,
//! channel, signal) and adds it on TX and reads it on RX (plan: "radiotap stripped and
//! added by the helper"). The guest sees and sends plain 802.11 frames, which is exactly
//! what the AirportMtkWlan-derived kext builds and parses.

/// Message tag, first byte of every SEQPACKET message.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsgType {
    /// Helper -> device: hello, carries the negotiated protocol version.
    Hello = 0x01,
    /// Device -> helper: an 802.11 frame to transmit on the radio.
    TxFrames = 0x02,
    /// Helper -> device: one or more 802.11 frames received from the radio.
    RxFrames = 0x03,
    /// Device -> helper: the guest's current AWDL (or infrastructure) MAC; the helper
    /// registers it with the firmware so unicast to the guest is hardware-ACKed.
    SetMac = 0x04,
    /// Device -> helper: pin the radio to a channel (`u16`_le). The helper ignores
    /// channels outside its regulatory allow-list and keeps the last good one.
    SetChannel = 0x05,
    /// Device -> helper: request a [`Stats`] snapshot (for the guest's ioaudit).
    GetStats = 0x06,
    /// Helper -> device: a [`Stats`] snapshot, in reply to [`MsgType::GetStats`].
    Stats = 0x07,
}

impl MsgType {
    /// The tag as its wire byte.
    pub fn byte(self) -> u8 {
        self as u8
    }

    /// The tag from a wire byte, or `None` if it is not a known type.
    pub fn from_byte(b: u8) -> Option<Self> {
        Some(match b {
            0x01 => Self::Hello,
            0x02 => Self::TxFrames,
            0x03 => Self::RxFrames,
            0x04 => Self::SetMac,
            0x05 => Self::SetChannel,
            0x06 => Self::GetStats,
            0x07 => Self::Stats,
            _ => return None,
        })
    }
}

/// Current protocol version, sent in [`MsgType::Hello`]. Bump on any incompatible
/// change; the helper refuses a mismatched QEMU rather than misparsing frames.
pub const PROTOCOL_VERSION: u8 = 1;

/// Largest 802.11 MSDU, so a batch is sized with headroom for the tag and counts.
pub const MAX_FRAME: usize = 2352;

/// Radiotap-free 802.11 frames, batched into one message to amortize the socket
/// syscall under AWDL's bursty load. Layout, all after the [`MsgType`] byte:
///
/// ```text
/// u16_le count          // number of frames
/// { u16_le len, [u8; len] frame } * count
/// ```
///
/// A single AWDL beacon plus its follow-ups fits in one message; the device flushes at
/// the AWDL CW boundary so the helper sees the same batching the hardware would.
pub struct Frames<'a> {
    /// The concatenated frame bytes after the count field, ready to iterate.
    pub body: &'a [u8],
}

impl<'a> Frames<'a> {
    /// Parses the body after the [`MsgType`] byte. `body` starts at the `count` field.
    pub fn parse(body: &'a [u8]) -> Option<Self> {
        // The length fields are validated by the iterator, not here, so a truncated
        // count does not panic; the reader just yields fewer frames and stops.
        if body.len() < 2 {
            return None;
        }
        Some(Self { body })
    }
}

/// Iterates the length-prefixed frames of a [`Frames`] body, past the count field.
pub struct FrameIter<'a> {
    rest: &'a [u8],
    remaining: u16,
}

impl Frames<'_> {
    /// A reader over the frames. A malformed length stops iteration rather than
    /// trusting the count, so a hostile or buggy peer cannot read past the message.
    pub fn iter(&self) -> FrameIter<'_> {
        let count = u16::from_le_bytes([self.body[0], self.body[1]]);
        FrameIter {
            rest: &self.body[2..],
            remaining: count,
        }
    }
}

impl<'a> Iterator for FrameIter<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 || self.rest.len() < 2 {
            return None;
        }
        let len = u16::from_le_bytes([self.rest[0], self.rest[1]]) as usize;
        let data = self.rest.get(2..2 + len)?;
        self.rest = &self.rest[2 + len..];
        self.remaining -= 1;
        Some(data)
    }
}

/// Appends frames to a message buffer for [`MsgType::TxFrames`] / [`MsgType::RxFrames`].
/// The caller writes the tag byte first, then calls [`FrameWriter::frame`] per frame,
/// then [`FrameWriter::finish`] to backfill the count.
pub struct FrameWriter {
    buf: Vec<u8>,
    count: u16,
}

impl FrameWriter {
    /// Starts a new batch message with the given tag byte.
    pub fn new(tag: u8) -> Self {
        let mut buf = Vec::with_capacity(MAX_FRAME + 64);
        buf.push(tag);
        buf.extend_from_slice(&0u16.to_le_bytes()); // count, backfilled in finish()
        Self { buf, count: 0 }
    }

    /// Adds one frame, clamped to [`MAX_FRAME`]; returns `false` if it was dropped for
    /// being empty or the batch being full (so the caller can flush and start over).
    pub fn frame(&mut self, frame: &[u8]) -> bool {
        if frame.is_empty() || frame.len() > MAX_FRAME {
            return false;
        }
        // Reserve room for one more length prefix; if the batch would exceed the socket
        // buffer the caller should flush. We leave the size check to the caller by
        // growing unbounded here and exposing `len`.
        self.buf
            .extend_from_slice(&(frame.len() as u16).to_le_bytes());
        self.buf.extend_from_slice(frame);
        self.count = self.count.wrapping_add(1);
        true
    }

    /// Backfills the count and returns the finished message, ready for one `send`.
    pub fn finish(mut self) -> Vec<u8> {
        let n = self.count.to_le_bytes();
        self.buf[1] = n[0];
        self.buf[2] = n[1];
        self.buf
    }

    /// Bytes so far, for the caller's flush-on-full check. Used once the guest rings
    /// are sized and batches span messages.
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// Whether the batch holds no frames yet.
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

/// Whether an 802.11 frame is a management deauthentication (subtype 12) or
/// disassociation (subtype 10) frame, per the frame control's first byte: bits 2-3 are
/// the type (0 = management), bits 4-7 the subtype.
///
/// The helper drops these from the guest's TX path. The BSS's own deauth and disassoc
/// flow lives inside the QEMU device, which consumes frames addressed to its BSS before
/// they reach the helper; so a deauth that does reach the helper is either broadcast or
/// aimed at another network's BSSID, and putting it on the air would kick networks the
/// host and its neighbours belong to.
pub fn is_deauth_or_disassoc(frame: &[u8]) -> bool {
    match frame.first() {
        Some(&fc) => (fc & 0x0c) == 0x00 && matches!(fc >> 4, 0x0a | 0x0c),
        None => false,
    }
}

/// Radio counters, in reply to [`MsgType::GetStats`]; the guest surfaces them in its
/// `airportd`/`ioaudit` output, and they are what we watch during bring-up. Body, after
/// the tag byte, is this struct in little-endian field order.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    /// Frames delivered to the guest.
    pub rx_frames: u64,
    /// Bytes of 802.11 frame body delivered to the guest.
    pub rx_bytes: u64,
    /// Frames the guest asked to transmit.
    pub tx_frames: u64,
    /// Frames the helper could not hand to the radio (queue full, interface down).
    pub tx_dropped: u64,
    /// Channel the radio is pinned to right now.
    pub channel: u16,
    /// Whether the guest's MAC is currently registered for hardware ACK (the S2 method).
    pub mac_registered: u8,
    /// Pad to keep the struct a whole number of words.
    pub _pad: [u8; 5],
}

impl Stats {
    /// Serializes to the message body after the tag byte.
    pub fn to_bytes(self) -> Vec<u8> {
        let mut v = Vec::with_capacity(40);
        for f in [
            self.rx_frames,
            self.rx_bytes,
            self.tx_frames,
            self.tx_dropped,
        ] {
            v.extend_from_slice(&f.to_le_bytes());
        }
        v.extend_from_slice(&self.channel.to_le_bytes());
        v.push(self.mac_registered);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let mut w = FrameWriter::new(MsgType::RxFrames.byte());
        assert!(w.frame(&[0xd0, 0x00]));
        assert!(w.frame(&[0x80, 0x08, 0xff]));
        let msg = w.finish();
        assert_eq!(msg[0], MsgType::RxFrames.byte());
        let frames = Frames::parse(&msg[1..]).unwrap();
        let got: Vec<&[u8]> = frames.iter().collect();
        assert_eq!(got, vec![[0xd0, 0x00].as_slice(), &[0x80, 0x08, 0xff]]);
    }

    #[test]
    fn truncated_batch_stops_at_the_truncation() {
        // count says two frames, the second one's bytes are not there: the iterator
        // yields the first and halts, it does not read past the message.
        let mut w = FrameWriter::new(MsgType::TxFrames.byte());
        w.frame(&[1, 2, 3]);
        let mut msg = w.finish();
        msg[1] = 2; // claim two frames
        let frames = Frames::parse(&msg[1..]).unwrap();
        let got: Vec<&[u8]> = frames.iter().collect();
        assert_eq!(got, vec![[1u8, 2, 3].as_slice()]);
    }

    #[test]
    fn empty_frame_is_dropped() {
        let mut w = FrameWriter::new(MsgType::RxFrames.byte());
        assert!(!w.frame(&[]));
        assert!(!w.frame(&[0u8; MAX_FRAME + 1]));
    }

    #[test]
    fn deauth_and_disassoc_are_named_and_nothing_else_is() {
        // Management subtype 12 (0xc) and 10 (0xa), with flags in byte 1: the to-DS
        // bit does not change the subtype.
        assert!(is_deauth_or_disassoc(&[0xc0, 0x00]));
        assert!(is_deauth_or_disassoc(&[0xc0, 0x01])); // to-DS bit set, still deauth
        assert!(is_deauth_or_disassoc(&[0xa0, 0x00]));
        // Beacons (subtype 8), auth (11), action (13), data and QoS data are not.
        assert!(!is_deauth_or_disassoc(&[0x80, 0x00]));
        assert!(!is_deauth_or_disassoc(&[0xb0, 0x00]));
        assert!(!is_deauth_or_disassoc(&[0xd0, 0x00])); // action, not deauth
        assert!(!is_deauth_or_disassoc(&[0x08, 0x00]));
        assert!(!is_deauth_or_disassoc(&[])); // a runt is nothing to filter
    }

    #[test]
    fn stats_are_le_field_order() {
        let s = Stats {
            rx_frames: 1,
            rx_bytes: 2,
            tx_frames: 3,
            tx_dropped: 4,
            channel: 149,
            mac_registered: 1,
            _pad: [0; 5],
        };
        let b = s.to_bytes();
        assert_eq!(&b[0..8], &1u64.to_le_bytes());
        assert_eq!(&b[32..34], &149u16.to_le_bytes());
        assert_eq!(b[34], 1);
    }
}
