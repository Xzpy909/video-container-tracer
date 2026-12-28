//! The headers of frames of sound.

use crate::Codec;
use crate::bits::Bits;

/// What the start of a frame says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Header {
    /// Size of the frame with its header. 0 if this is not a frame.
    pub size: usize,
    /// How many samples each channel has.
    pub samples: u32,
    /// 0 if it is not known.
    pub sample_rate: u32,
    pub channels: u32,
    /// Whether decoding can start here.
    pub is_key: bool,
    pub joins: Joins,
    /// Whether it is unlikely that this is something else.
    pub is_certain: bool,
}

/// What a part of a frame belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Joins {
    /// It starts a frame.
    #[default]
    Nothing,
    /// To the part before it, if that starts a frame and is of another kind. It
    /// can also be alone.
    Core,
    /// To whatever is before it.
    Anything,
}

const NOT_A_FRAME: Header = Header {
    size: 0,
    samples: 0,
    sample_rate: 0,
    channels: 0,
    is_key: false,
    joins: Joins::Nothing,
    is_certain: false,
};

pub(super) enum Parser {
    Adts,
    /// With what the last configuration said.
    Latm(Header),
    Mpeg,
    /// Also E-AC-3, because the two can be mixed.
    Ac3,
    Dts,
    /// With what the last frame with a header said.
    TrueHd(Header),
    Atrac3Plus,
}

impl Parser {
    pub fn new(codec: Codec) -> Option<Parser> {
        Some(match codec {
            Codec::Aac => Parser::Adts,
            Codec::AacLatm => Parser::Latm(NOT_A_FRAME),
            Codec::Mp3 => Parser::Mpeg,
            Codec::Ac3 | Codec::Eac3 => Parser::Ac3,
            Codec::Dts => Parser::Dts,
            Codec::TrueHd => Parser::TrueHd(NOT_A_FRAME),
            Codec::Atrac3Plus => Parser::Atrac3Plus,
            _ => return None,
        })
    }

    /// Whether frames can consist of several parts with a header.
    pub fn has_extensions(&self) -> bool {
        matches!(self, Parser::Ac3 | Parser::Dts)
    }

    /// Whether a frame can start with a byte.
    pub fn can_start(&self, byte: u8) -> bool {
        match self {
            Parser::Adts | Parser::Mpeg => byte == 0xff,
            Parser::Latm(_) => byte == 0x56,
            Parser::Ac3 => byte == 0x0b,
            Parser::Atrac3Plus => byte == 0x0f,
            Parser::Dts => byte == 0x7f || byte == 0x64,
            // The first sign comes later.
            Parser::TrueHd(_) => true,
        }
    }

    /// Reads the header at the start of the data. Returns `None` if there is not
    /// enough data. `is_synced` tells that there should be a frame.
    pub fn parse(&mut self, data: &[u8], is_synced: bool) -> Option<Header> {
        match self {
            Parser::Adts => adts(data),
            Parser::Latm(last) => latm(data, last),
            Parser::Mpeg => mpeg(data),
            Parser::Ac3 => ac3(data),
            Parser::Atrac3Plus => atrac3_plus(data),
            Parser::Dts => dts(data),
            Parser::TrueHd(last) => true_hd(data, last, is_synced),
        }
    }
}

const AAC_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

fn aac_channels(configuration: u32) -> u32 {
    match configuration {
        7 | 12 | 14 => 8,
        11 => 7,
        // In 0, the frame itself has the details.
        1..=6 => configuration,
        _ => 0,
    }
}

/// AAC with ADTS headers (ISO/IEC 13818-7).
fn adts(data: &[u8]) -> Option<Header> {
    let start = data.get(..7)?;
    if start[0] != 0xff || start[1] & 0xf6 != 0xf0 {
        return Some(NOT_A_FRAME);
    }
    let mut bits = Bits::new(&start[2..]);
    bits.skip(2)?;
    let rate = bits.read(4)?;
    bits.skip(1)?;
    let channels = bits.read(3)?;
    bits.skip(4)?;
    let size = bits.read(13)? as usize;
    bits.skip(11)?;
    let blocks = bits.read(2)? + 1;
    let Some(&sample_rate) = AAC_RATES.get(rate as usize).filter(|_| size > 7) else {
        return Some(NOT_A_FRAME);
    };
    Some(Header {
        size,
        samples: 1024 * blocks,
        sample_rate,
        channels: aac_channels(channels),
        is_key: true,
        ..NOT_A_FRAME
    })
}

/// AAC in LATM with LOAS headers (ISO/IEC 14496-3, clause 1.7).
fn latm(data: &[u8], last: &mut Header) -> Option<Header> {
    let start = data.get(..3)?;
    if start[0] != 0x56 || start[1] & 0xe0 != 0xe0 {
        return Some(NOT_A_FRAME);
    }
    let size = usize::from(start[1] & 31) << 8 | usize::from(start[2]);
    if size == 0 {
        return Some(NOT_A_FRAME);
    }
    // The configuration is short.
    let contents = &data[3..data.len().min(3 + size)];
    if contents.len() < size.min(32) {
        return None;
    }
    if let Some(header) = latm_config(contents) {
        *last = header;
    }
    Some(Header {
        size: 3 + size,
        is_key: true,
        ..*last
    })
}

/// Reads `StreamMuxConfig` in its usual form.
fn latm_config(data: &[u8]) -> Option<Header> {
    let mut bits = Bits::new(data);
    // The same as before, or version 1.
    if bits.flag()? || bits.flag()? {
        return None;
    }
    bits.skip(1)?;
    let blocks = bits.read(6)? + 1;
    bits.skip(7)?;
    let header = aac_config(&mut bits)?;
    Some(Header {
        samples: blocks * header.samples,
        ..header
    })
}

/// Reads `AudioSpecificConfig` (ISO/IEC 14496-3, clause 1.6.2.1).
pub(super) fn aac_config(bits: &mut Bits) -> Option<Header> {
    let object_type = |bits: &mut Bits| match bits.read(5)? {
        31 => Some(32 + bits.read(6)?),
        kind => Some(kind),
    };
    let rate = |bits: &mut Bits| match bits.read(4)? {
        15 => bits.read(24),
        index => AAC_RATES.get(index as usize).copied(),
    };
    let mut kind = object_type(bits)?;
    let sample_rate = rate(bits)?;
    let channels = bits.read(4)?;
    if kind == 5 || kind == 29 {
        rate(bits)?;
        kind = object_type(bits)?;
    }
    let is_short = matches!(kind, 1..=4) && bits.flag()?;
    Some(Header {
        samples: if is_short { 960 } else { 1024 },
        sample_rate,
        channels: aac_channels(channels),
        ..NOT_A_FRAME
    })
}

/// MPEG-1 and MPEG-2 audio, all layers.
fn mpeg(data: &[u8]) -> Option<Header> {
    // In kbit/s, for layers I to III of MPEG-1, and for I, and II and III of
    // MPEG-2.
    const RATES: [[u32; 14]; 5] = [
        [
            32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
        ],
        [
            32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
        ],
        [
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ],
        [
            32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
        ],
        [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    ];
    let start = data.get(..4)?;
    let version = start[1] >> 3 & 3;
    let layer = 4 - usize::from(start[1] >> 1 & 3);
    let rate = usize::from(start[2] >> 4);
    let frequency = usize::from(start[2] >> 2 & 3);
    let is_header = start[0] == 0xff && start[1] >= 0xe0 && version != 1;
    if !is_header || layer == 4 || !(1..15).contains(&rate) || frequency == 3 {
        return Some(NOT_A_FRAME);
    }
    let is_mpeg1 = version == 3;
    let row = match (is_mpeg1, layer) {
        (true, _) => layer - 1,
        (false, 1) => 3,
        (false, _) => 4,
    };
    let bit_rate = RATES[row][rate - 1] * 1000;
    let halvings = match version {
        3 => 0,
        2 => 1,
        _ => 2,
    };
    let sample_rate = [44100, 48000, 32000][frequency] >> halvings;
    let padding = u32::from(start[2] >> 1 & 1);
    let (samples, size) = match (layer, is_mpeg1) {
        (1, _) => (384, (12 * bit_rate / sample_rate + padding) * 4),
        (3, false) => (576, 72 * bit_rate / sample_rate + padding),
        _ => (1152, 144 * bit_rate / sample_rate + padding),
    };
    Some(Header {
        size: size as usize,
        samples,
        sample_rate,
        channels: if start[3] >> 6 == 3 { 1 } else { 2 },
        is_key: true,
        ..NOT_A_FRAME
    })
}

/// AC-3 and E-AC-3 (ETSI TS 102 366).
fn ac3(data: &[u8]) -> Option<Header> {
    const CHANNELS: [u32; 8] = [2, 1, 2, 3, 3, 4, 4, 5];
    const FREQUENCIES: [u32; 3] = [48000, 44100, 32000];
    // In kbit/s.
    const RATES: [usize; 19] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
    ];
    let start = data.get(..8)?;
    if start[..2] != [0x0b, 0x77] {
        return Some(NOT_A_FRAME);
    }
    let frequency = usize::from(start[4] >> 6);
    match start[5] >> 3 {
        version @ 0..=10 => {
            let code = usize::from(start[4] & 63);
            let (Some(&rate), Some(&sample_rate)) =
                (RATES.get(code / 2), FREQUENCIES.get(frequency))
            else {
                return Some(NOT_A_FRAME);
            };
            // There are 1536 samples.
            let words = match frequency {
                0 => rate * 2,
                1 => rate * 96_000 / 44_100 + code % 2,
                _ => rate * 3,
            };
            let mut bits = Bits::new(&start[6..]);
            let mode = bits.read(3)?;
            // Levels for mixing come before the flag for the LFE channel.
            let levels = match mode {
                2 => 2,
                mode => {
                    let has_center = mode & 1 == 1 && mode != 1;
                    usize::from(has_center) * 2 + (mode & 4) as usize / 2
                }
            };
            bits.skip(levels)?;
            Some(Header {
                size: words * 2,
                samples: 1536,
                sample_rate: sample_rate >> version.saturating_sub(8),
                channels: CHANNELS[mode as usize] + u32::from(bits.flag()?),
                is_key: true,
                ..NOT_A_FRAME
            })
        }
        11..=16 => {
            let mut bits = Bits::new(&start[2..]);
            let kind = bits.read(2)?;
            let substream = bits.read(3)?;
            let size = (bits.read(11)? as usize + 1) * 2;
            bits.skip(2)?;
            let second = bits.read(2)? as usize;
            let (sample_rate, blocks) = match (FREQUENCIES.get(frequency), second) {
                (Some(&rate), _) => (rate, [1, 2, 3, 6][second]),
                (None, 3) => return Some(NOT_A_FRAME),
                (None, _) => (FREQUENCIES[second] / 2, 6),
            };
            let mode = bits.read(3)? as usize;
            if kind == 3 || size < 8 {
                return Some(NOT_A_FRAME);
            }
            Some(Header {
                size,
                samples: blocks * 256,
                sample_rate,
                channels: CHANNELS[mode] + u32::from(bits.flag()?),
                is_key: true,
                joins: match kind == 1 || substream > 0 {
                    true => Joins::Anything,
                    false => Joins::Nothing,
                },
                ..NOT_A_FRAME
            })
        }
        _ => Some(NOT_A_FRAME),
    }
}

/// ATRAC3+ with the headers that it has in files of the PSP.
fn atrac3_plus(data: &[u8]) -> Option<Header> {
    const SIZE: usize = 8;
    const RATES: [u32; 5] = [32000, 44100, 48000, 88200, 96000];
    const CHANNELS: [u32; 8] = [0, 1, 2, 3, 4, 6, 7, 8];
    let start: &[u8; SIZE] = data.first_chunk()?;
    let &[0x0f, 0xd0, high, low, 0, 0, 0, 0] = start else {
        return Some(NOT_A_FRAME);
    };
    let format = usize::from(u16::from_be_bytes([high, low]));
    let channels = CHANNELS[format >> 10 & 7];
    let Some(&sample_rate) = RATES.get(format >> 13).filter(|_| channels > 0) else {
        return Some(NOT_A_FRAME);
    };
    Some(Header {
        size: SIZE + (format & 0x3ff) * 8 + 8,
        samples: 2048,
        sample_rate,
        channels,
        is_key: true,
        ..NOT_A_FRAME
    })
}

/// DTS and its extensions (ETSI TS 102 114).
fn dts(data: &[u8]) -> Option<Header> {
    const CHANNELS: [u32; 16] = [1, 2, 2, 2, 2, 3, 3, 4, 4, 5, 6, 6, 6, 7, 8, 8];
    const FREQUENCIES: [u32; 16] = [
        0, 8000, 16000, 32000, 0, 0, 11025, 22050, 44100, 0, 0, 12000, 24000, 48000, 0, 0,
    ];
    let start = data.get(..4)?;
    if start == [0x64, 0x58, 0x20, 0x25] {
        return dts_extension(data);
    }
    if start != [0x7f, 0xfe, 0x80, 0x01] {
        return Some(NOT_A_FRAME);
    }
    let mut bits = Bits::new(data.get(4..12)?);
    bits.skip(7)?;
    let blocks = bits.read(7)? + 1;
    let size = bits.read(14)? as usize + 1;
    let mode = bits.read(6)? as usize;
    let sample_rate = FREQUENCIES[bits.read(4)? as usize];
    bits.skip(15)?;
    let has_lfe = matches!(bits.read(2)?, 1 | 2);
    if sample_rate == 0 || size < 96 {
        return Some(NOT_A_FRAME);
    }
    Some(Header {
        size,
        samples: blocks * 32,
        sample_rate,
        channels: CHANNELS
            .get(mode)
            .map_or(0, |channels| channels + u32::from(has_lfe)),
        is_key: true,
        ..NOT_A_FRAME
    })
}

/// An extension substream, which is alone in DTS Express.
fn dts_extension(data: &[u8]) -> Option<Header> {
    let mut bits = Bits::new(data.get(4..16)?);
    bits.skip(8)?;
    let index = bits.read(2)?;
    let is_long = bits.flag()?;
    let (header, size) = match is_long {
        true => (bits.read(12)?, bits.read(20)?),
        false => (bits.read(8)?, bits.read(16)?),
    };
    if header + 1 < 12 || size < header {
        return Some(NOT_A_FRAME);
    }
    // The clock and how many of its units the frame lasts.
    let (samples, sample_rate) = match bits.flag()? {
        true => {
            let clock = bits.read(2)? as usize;
            let duration = (bits.read(3)? + 1) * 512;
            (duration, [32000, 44100, 48000, 0][clock])
        }
        false => (0, 0),
    };
    Some(Header {
        size: size as usize + 1,
        samples,
        sample_rate,
        channels: 0,
        is_key: true,
        joins: if index == 0 {
            Joins::Core
        } else {
            Joins::Anything
        },
        ..NOT_A_FRAME
    })
}

/// Dolby TrueHD access units.
fn true_hd(data: &[u8], last: &mut Header, is_synced: bool) -> Option<Header> {
    let start = data.get(..12)?;
    let size = usize::from(u16::from_be_bytes([start[0] & 15, start[1]])) * 2;
    if start[4..8] != [0xf8, 0x72, 0x6f, 0xba] {
        return Some(match is_synced && size >= 4 {
            true => Header {
                size,
                is_key: false,
                is_certain: false,
                ..*last
            },
            false => NOT_A_FRAME,
        });
    }
    // How many channels each bit stands for, from the last one on. Left and
    // right are the first.
    const COUNTS: [u32; 13] = [2, 1, 1, 2, 2, 2, 2, 1, 1, 2, 2, 1, 1];
    let format = u32::from_be_bytes([start[8], start[9], start[10], start[11]]);
    let code = format >> 28;
    let base = if code & 8 == 0 { 48000 } else { 44100 };
    if size < 12 || code & 7 > 2 {
        return Some(NOT_A_FRAME);
    }
    let channels = match (format & 0x1fff, format >> 15 & 31) {
        (0, six) => six,
        (eight, _) => eight,
    };
    let counts = (0..)
        .zip(COUNTS)
        .filter(|(bit, _)| channels >> bit & 1 == 1);
    *last = Header {
        size,
        samples: 40 << (code & 7),
        sample_rate: base << (code & 7),
        channels: counts.map(|(_, count)| count).sum(),
        is_key: true,
        joins: Joins::Nothing,
        is_certain: true,
    };
    Some(*last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        let header = adts(&[0xff, 0xf1, 0x4c, 0x80, 0x2e, 0x7f, 0xfc]).unwrap();
        assert_eq!(
            (header.size, header.sample_rate, header.channels),
            (371, 48000, 2)
        );
        // 128 kbit/s and 44.1 kHz.
        let header = mpeg(&[0xff, 0xfb, 0x90, 0]).unwrap();
        assert_eq!((header.size, header.samples), (417, 1152));
        assert_eq!(mpeg(&[0xff, 0xfb, 0xf0, 0]), Some(NOT_A_FRAME));
        // 448 kbit/s and 5.1 channels.
        let header = ac3(&[0x0b, 0x77, 0, 0, 0x1e, 0x40, 0xe1, 0]).unwrap();
        assert_eq!((header.size, header.channels), (1792, 6));
        // 44.1 kHz does not divide evenly.
        let header = ac3(&[0x0b, 0x77, 0, 0, 0x41, 0x40, 0x40, 0]).unwrap();
        assert_eq!((header.size, header.channels), (140, 2));
        assert_eq!(ac3(&[0x0b, 0x77, 0]), None);
    }

    #[test]
    fn express_dts() {
        // A short header of 16 bytes, 256 bytes in all, 2 * 512 samples.
        let mut bits = String::from("00000000" /* any */);
        bits += "000";
        bits += "00001111";
        bits += "0000000011111111";
        bits += "1";
        bits += "10";
        bits += "001";
        let mut data = vec![0x64, 0x58, 0x20, 0x25];
        bits += &"0".repeat(96 - bits.len());
        for byte in bits.as_bytes().chunks(8) {
            data.push(byte.iter().fold(0, |value, bit| value << 1 | (bit - b'0')));
        }
        let header = dts(&data).unwrap();
        assert_eq!((header.size, header.samples), (256, 1024));
        assert_eq!(header.sample_rate, 48000);
    }
}
