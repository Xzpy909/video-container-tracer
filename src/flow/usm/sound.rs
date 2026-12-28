//! The header of sound in ADX and HCA, and how to divide it.

use super::table::u16_at;
use crate::AudioInfo;

/// How sound is divided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sound {
    Adx {
        /// Size of a block, which has one channel.
        block: usize,
        channels: usize,
        /// How many samples a block has.
        samples: u32,
        rate: u32,
    },
    Hca {
        /// Size of a frame.
        frame: usize,
        rate: u32,
    },
}

pub(super) struct Header {
    pub sound: Sound,
    /// Its size.
    pub size: usize,
    pub info: AudioInfo,
    pub is_encrypted: bool,
}

/// The first two bytes of what comes after the last block of ADX, and of its header.
const ADX_END: [u8; 2] = [0x80, 1];
const ADX: [u8; 2] = [0x80, 0];

const HCA_SAMPLES: u32 = 1024;

impl Header {
    pub fn parse(data: &[u8]) -> Option<Header> {
        if data.starts_with(&ADX) {
            Header::adx(data)
        } else {
            Header::hca(data)
        }
    }

    fn adx(data: &[u8]) -> Option<Header> {
        let size = usize::from(u16_at(data, 2)?) + 4;
        let &[block, bits, channels, high, low_1, low_2, low_3] = data.get(5..12)? else {
            return None;
        };
        let rate = u32::from_be_bytes([high, low_1, low_2, low_3]);
        let has_size = block > 2 && bits > 0 && channels > 0 && rate > 0;
        if !has_size || size < 20 || size > data.len() {
            return None;
        }
        Some(Header {
            sound: Sound::Adx {
                block: block.into(),
                channels: channels.into(),
                samples: (u32::from(block) - 2) * 8 / u32::from(bits),
                rate,
            },
            size,
            info: AudioInfo {
                channels: channels.into(),
                sample_rate: rate,
                pcm: None,
            },
            is_encrypted: matches!(data[19], 8 | 9),
        })
    }

    /// The names of the parts can have their highest bits set, if it is encrypted.
    fn hca(data: &[u8]) -> Option<Header> {
        let is_named = |at: usize, name: &[u8; 4]| {
            let found = data.get(at..at + 4);
            found.is_some_and(|found| found.iter().zip(name).all(|(a, b)| a & 0x7f == *b))
        };
        let size = usize::from(u16_at(data, 6)?);
        if !is_named(0, b"HCA\0") || size < 24 || size > data.len() || !is_named(8, b"fmt\0") {
            return None;
        }
        let channels = data[12];
        let rate = u32::from_be_bytes([0, data[13], data[14], data[15]]);
        // This part has 16 bytes.
        let is_known = is_named(24, b"comp") || is_named(24, b"dec\0");
        let frame = usize::from(u16_at(data, 28)?);
        if !is_known || frame < 8 || rate == 0 || channels == 0 {
            return None;
        }
        let mut names = (24..size.saturating_sub(6)).filter(|&at| is_named(at, b"ciph"));
        // 1 is also for a way of hiding it, but without a key.
        let kind = names.next().and_then(|at| u16_at(data, at + 4));
        Some(Header {
            sound: Sound::Hca { frame, rate },
            size,
            info: AudioInfo {
                channels: channels.into(),
                sample_rate: rate,
                pcm: None,
            },
            is_encrypted: kind.is_some_and(|kind| kind > 1),
        })
    }
}

impl Sound {
    /// How large the smallest part is that can be decoded.
    pub fn unit(&self) -> usize {
        match *self {
            Sound::Adx {
                block, channels, ..
            } => block * channels,
            Sound::Hca { frame, .. } => frame,
        }
    }

    /// How many samples each unit has, and how many there are in a second.
    pub fn samples(&self) -> (u32, u32) {
        match *self {
            Sound::Adx { samples, rate, .. } => (samples, rate),
            Sound::Hca { rate, .. } => (HCA_SAMPLES, rate),
        }
    }

    /// How many of some units to have in a packet.
    pub fn packet(&self, units: usize) -> usize {
        match self {
            Sound::Adx { .. } => units,
            Sound::Hca { .. } => 1,
        }
    }

    /// Whether the sound ends before a unit.
    pub fn is_end(&self, unit: &[u8]) -> bool {
        matches!(self, Sound::Adx { .. }) && unit.starts_with(&ADX_END)
    }
}
