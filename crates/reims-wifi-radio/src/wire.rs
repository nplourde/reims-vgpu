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
    /// Legacy device -> helper: the guest's station MAC. New devices use Identity
    /// for both independently acknowledged contexts.
    SetMac = 0x04,
    /// Device -> helper: pin the radio to a channel (`u16`_le). The helper ignores
    /// channels outside its regulatory allow-list and keeps the last good one.
    SetChannel = 0x05,
    /// Device -> helper: request a [`Stats`] snapshot (for the guest's ioaudit).
    GetStats = 0x06,
    /// Helper -> device: a [`Stats`] snapshot, in reply to [`MsgType::GetStats`].
    Stats = 0x07,
    /// Device -> helper: u32 request, u8 kind (0 station, 1 AWDL),
    /// u8 enabled (0/1), six MAC bytes. Disabled requests carry a zero MAC.
    Identity = 0x08,
    /// Helper -> device: u32 request, u32 status (0 success, 1 invalid,
    /// 2 unavailable, 3 backend failure).
    IdentityResult = 0x09,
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
            0x08 => Self::Identity,
            0x09 => Self::IdentityResult,
            _ => return None,
        })
    }
}

/// Current protocol version, sent in [`MsgType::Hello`]. Bump on any incompatible
/// change; the helper refuses a mismatched QEMU rather than misparsing frames.
pub const PROTOCOL_VERSION: u8 = 1;

/// Optional Hello extension: u32 capabilities after the original version byte.
/// Old devices ignore it; new devices never send Identity to an old helper.
pub const CAP_IDENTITIES: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdentityRequest {
    pub sequence: u32,
    pub kind: usize,
    pub mac: Option<[u8; 6]>,
}

pub fn valid_mac(mac: &[u8; 6]) -> bool {
    mac[0] & 1 == 0 && *mac != [0; 6]
}

impl IdentityRequest {
    pub fn parse(body: &[u8]) -> Option<Self> {
        if body.len() != 12 || body[4] > 1 || body[5] > 1 {
            return None;
        }
        let mac: [u8; 6] = body[6..12].try_into().ok()?;
        if (body[5] == 1 && !valid_mac(&mac)) || (body[5] == 0 && mac != [0; 6]) {
            return None;
        }
        Some(Self {
            sequence: u32::from_le_bytes(body[..4].try_into().ok()?),
            kind: body[4] as usize,
            mac: (body[5] == 1).then_some(mac),
        })
    }
}

pub fn identity_result(sequence: u32, status: u32) -> Vec<u8> {
    let mut msg = vec![MsgType::IdentityResult.byte()];
    msg.extend_from_slice(&sequence.to_le_bytes());
    msg.extend_from_slice(&status.to_le_bytes());
    msg
}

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
    fn identity_requests_are_exact_and_validate_enable_and_mac() {
        let mut b = vec![7, 0, 0, 0, 1, 1, 2, 1, 2, 3, 4, 5];
        assert_eq!(IdentityRequest::parse(&b).unwrap().sequence, 7);
        assert!(IdentityRequest::parse(&b[..11]).is_none());
        b.push(0);
        assert!(IdentityRequest::parse(&b).is_none());
        b.pop();
        b[5] = 2;
        assert!(IdentityRequest::parse(&b).is_none());
        b[5] = 1;
        b[6] = 3;
        assert!(IdentityRequest::parse(&b).is_none());
        b[5] = 0;
        assert!(IdentityRequest::parse(&b).is_none());
        b[6..].fill(0);
        assert_eq!(IdentityRequest::parse(&b).unwrap().mac, None);
        b[4] = 2;
        assert!(IdentityRequest::parse(&b).is_none());
        assert_eq!(identity_result(7, 3), vec![9, 7, 0, 0, 0, 3, 0, 0, 0]);
    }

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
