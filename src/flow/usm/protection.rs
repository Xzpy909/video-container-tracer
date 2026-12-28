//! Tells whether contents are encrypted. The file does not say so for most of them, but
//! then they lack what is in each picture or block of sound.
//!
//! Only the later part of a chunk is ever encrypted, so that headers can be read.

use super::sound::Sound;
use crate::Codec;

/// Smaller pictures are not encrypted.
const MIN_PICTURE: usize = 0x240;
/// Where the encrypted part of each kind of chunk starts.
const PICTURE_START: usize = 0x40;
const SOUND_START: usize = 0x140;

/// What a stream looked like so far.
#[derive(Default)]
pub(super) struct Signs {
    good: u32,
    bad: u32,
}

impl Signs {
    /// Whether this is enough to tell.
    pub fn is_clear(&self) -> bool {
        self.good + self.bad >= 32
    }

    pub fn is_encrypted(&self) -> bool {
        // By accident, some of it can look right.
        self.good + self.bad >= 2 && self.bad > self.good / 3
    }

    /// Looks at a chunk with a picture.
    pub fn picture(&mut self, codec: Codec, height: u32, data: &[u8]) {
        if data.len() < MIN_PICTURE {
            return;
        }
        let rest = &data[PICTURE_START..];
        let starts = |data: &[u8], is_slice: fn(u8) -> bool| {
            let mut parts = data.windows(4);
            parts.any(|part| part[..3] == [0, 0, 1] && is_slice(part[3]))
        };
        let is_good = match codec {
            // Each row has its own slice.
            Codec::Mpeg1Video if height > 16 => starts(rest, |byte| (1..=0xaf).contains(&byte)),
            Codec::H264 => {
                // It is somewhere after the parameters, if they are there.
                let is_slice = |byte: u8| matches!(byte & 0x1f, 1..=5);
                if starts(&data[..PICTURE_START], is_slice) {
                    return;
                }
                starts(rest, is_slice)
            }
            _ => return,
        };
        self.add(is_good);
    }

    /// Looks at a chunk with sound.
    pub fn sound(&mut self, sound: &Sound, data: &[u8]) {
        let Sound::Adx { block, .. } = *sound else {
            return;
        };
        let start = SOUND_START.next_multiple_of(block);
        for block in data.get(start..).unwrap_or_default().chunks_exact(block) {
            // The first bits of each block are 0.
            self.add(block[0] < 0x20);
        }
    }

    fn add(&mut self, is_good: bool) {
        match is_good {
            true => self.good += 1,
            false => self.bad += 1,
        }
    }
}
