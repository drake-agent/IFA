//! RTP datagrams (payload type 100) carrying HEVC per RFC 7798, put back
//! together into frames: all NALs under one RTP timestamp (media.md §2.5).

use std::time::Instant;

use idevice::core_device::RtpPacket;

/// The only payload type the phone's video uses.
pub const PAYLOAD_TYPE: u8 = 100;

const AGGREGATION: u8 = 48;
const FRAGMENT: u8 = 49;
pub const VPS: u8 = 32;
pub const SPS: u8 = 33;
pub const PPS: u8 = 34;
pub const AUD: u8 = 35;

/// The NAL unit type of a NAL (its first byte, bits 1..=6).
pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map(|b| (b >> 1) & 0x3f).unwrap_or(0xff)
}

/// One access unit.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub ts: u32,
    pub nals: Vec<Vec<u8>>,
    /// When its last packet arrived.
    pub arrival: Instant,
    /// Packets lost in the gap just before this frame's first packet.
    pub lost_before: u32,
    /// Packets lost while this frame was being received.
    pub lost_inside: u32,
}

impl Frame {
    /// Any IRAP slice (types 16..=23).
    pub fn is_keyframe(&self) -> bool {
        self.nals.iter().any(|n| (16..=23).contains(&nal_type(n)))
    }

    /// Any VCL NAL (type below 32).
    pub fn has_picture(&self) -> bool {
        self.nals.iter().any(|n| nal_type(n) < 32)
    }

    pub fn lost(&self) -> u32 {
        self.lost_before + self.lost_inside
    }

    /// The first NAL of a type, if any.
    pub fn first_of(&self, kind: u8) -> Option<&[u8]> {
        self.nals.iter().find_map(|n| (nal_type(n) == kind).then_some(n.as_slice()))
    }

    /// The MP4 sample: every NAL but VPS, SPS, PPS and AUD, each behind a
    /// 4-byte big-endian length.
    pub fn sample(&self) -> Vec<u8> {
        let kept = || self.nals.iter().filter(|n| !(VPS..=AUD).contains(&nal_type(n)));
        let mut out = Vec::with_capacity(kept().map(|n| 4 + n.len()).sum::<usize>());
        for n in kept() {
            out.extend_from_slice(&(n.len() as u32).to_be_bytes());
            out.extend_from_slice(n);
        }
        out
    }
}

struct Open {
    ts: u32,
    nals: Vec<Vec<u8>>,
    arrival: Instant,
    lost_before: u32,
    lost_inside: u32,
    /// The fragmented NAL being rebuilt.
    fu: Option<Vec<u8>>,
}

impl Open {
    fn close(self) -> Frame {
        Frame {
            ts: self.ts,
            nals: self.nals,
            arrival: self.arrival,
            lost_before: self.lost_before,
            lost_inside: self.lost_inside,
        }
    }
}

/// Puts datagrams back together into frames.
#[derive(Default)]
pub struct Assembler {
    last_seq: Option<u16>,
    open: Option<Open>,
    /// Packets lost in the gap after a closed frame, for the next one.
    carry: u32,
    /// Every packet lost so far.
    pub lost_total: u64,
    /// The timestamp of the first frame a loss damaged.
    pub first_damaged: Option<u32>,
}

impl Assembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take one datagram; the frames it completed, in order.
    pub fn push(&mut self, at: Instant, datagram: &[u8]) -> Vec<Frame> {
        let mut out = Vec::new();
        let Some(p) = RtpPacket::parse(datagram) else { return out };
        if p.payload_type != PAYLOAD_TYPE || p.payload.len() < 2 {
            return out;
        }
        let mut lost = 0u32;
        if let Some(last) = self.last_seq {
            let delta = p.sequence_number.wrapping_sub(last);
            if delta == 0 || delta > 0x8000 {
                return out;
            }
            lost = u32::from(delta - 1);
        }
        self.last_seq = Some(p.sequence_number);
        if lost > 0 {
            self.lost_total += u64::from(lost);
            match self.open.as_mut() {
                // The gap fell inside the frame being received.
                Some(o) => {
                    o.lost_inside += lost;
                    o.fu = None;
                    self.first_damaged.get_or_insert(o.ts);
                }
                // Between frames: the next packet's frame is the damaged one.
                None => {
                    self.carry += lost;
                    self.first_damaged.get_or_insert(p.timestamp);
                }
            }
        }
        if self.open.as_ref().is_some_and(|o| o.ts != p.timestamp) {
            out.push(self.open.take().expect("open frame").close());
        }
        let carry = std::mem::take(&mut self.carry);
        let open = self.open.get_or_insert_with(|| Open {
            ts: p.timestamp,
            nals: Vec::new(),
            arrival: at,
            lost_before: 0,
            lost_inside: 0,
            fu: None,
        });
        open.lost_before += carry;
        open.arrival = at;
        take_payload(open, p.payload);
        if p.marker {
            out.push(self.open.take().expect("open frame").close());
        }
        out
    }
}

fn take_payload(open: &mut Open, p: &[u8]) {
    match nal_type(p) {
        AGGREGATION => {
            let mut rest = &p[2..];
            while rest.len() >= 2 {
                let len = u16::from_be_bytes([rest[0], rest[1]]) as usize;
                if rest.len() < 2 + len {
                    break;
                }
                let nal = &rest[2..2 + len];
                if nal.len() >= 2 {
                    open.nals.push(nal.to_vec());
                }
                rest = &rest[2 + len..];
            }
        }
        FRAGMENT => {
            if p.len() < 3 {
                return;
            }
            let header = p[2];
            if header & 0x80 != 0 {
                let kind = header & 0x3f;
                let mut nal = vec![(p[0] & 0x81) | (kind << 1), p[1]];
                nal.extend_from_slice(&p[3..]);
                open.fu = Some(nal);
            } else if let Some(fu) = open.fu.as_mut() {
                fu.extend_from_slice(&p[3..]);
            }
            if header & 0x40 != 0
                && let Some(nal) = open.fu.take()
            {
                open.nals.push(nal);
            }
        }
        _ => open.nals.push(p.to_vec()),
    }
}
