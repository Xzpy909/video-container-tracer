//! The sound inside of frames of DV.
//!
//! Its samples are mixed up, so that damage to the tape does not hit a longer part of
//! it. It has either 16 bits, or 12 bits that are not linear and become 16 here. A
//! channel of the frame carries two tracks with stereo sound in the second case, and
//! otherwise one.

use super::frame::{BLOCK, Kind, SEQUENCE, System};
use crate::{AudioInfo, Codec, PcmFormat, Track};

/// Stereo sound for the time of a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sound {
    /// Tells the tracks apart.
    pub number: usize,
    pub rate: u32,
    /// Whether this is only there because the camera leaves space for another track.
    /// Cameras do not mark this reliably, so it depends on whether it is silent.
    pub is_unused: bool,
    /// Samples with 16 bits, with the lowest byte first.
    pub data: Vec<u8>,
}

impl Sound {
    /// How long it lasts, in nanoseconds.
    pub fn duration(&self) -> i64 {
        let samples = self.data.len() as i64 / 4;
        let rate = i64::from(self.rate);
        (samples * 1_000_000_000 + rate / 2) / rate
    }
}

/// What the frame says about the sound of a channel.
struct Format {
    rate: u32,
    has_12_bits: bool,
    /// How many samples each channel of the sound has.
    samples: usize,
    /// How many tracks there are in the whole frame.
    tracks: usize,
}

impl Format {
    fn find(channel: &[u8], system: &System) -> Option<Format> {
        // In one of the blocks with sound, which depends on the sequence.
        let mut packs = channel.chunks(SEQUENCE).zip([3, 0].into_iter().cycle());
        let pack = packs.find_map(|(sequence, block)| {
            let at = sound_block(block) + 3;
            sequence.get(at..at + 5).filter(|pack| pack[0] == 0x50)
        })?;
        let least = match system.is_50 {
            true => [1896, 1742, 1264],
            false => [1580, 1452, 1053],
        };
        let rate = usize::from(pack[4] >> 3 & 7);
        let has_12_bits = match pack[4] & 7 {
            0 => false,
            1 => true,
            _ => return None,
        };
        let tracks = match pack[3] & 0x1f {
            0 if has_12_bits => 2,
            0 => 1,
            2 => 2,
            3 => 4,
            _ => return None,
        };
        Some(Format {
            rate: *[48000, 44100, 32000].get(rate)?,
            has_12_bits,
            samples: least[rate] + usize::from(pack[1] & 0x3f),
            tracks,
        })
    }
}

/// Where a block with sound starts in a sequence.
fn sound_block(number: usize) -> usize {
    (6 + 16 * number) * BLOCK
}

/// Finds the sound in a frame, which has to be whole.
pub(crate) fn sounds(frame: &[u8], system: &System) -> Vec<Sound> {
    let mut out = Vec::new();
    // With 720 lines, every second frame has the other tracks.
    let is_second = system.kind == Kind::Progressive && frame.get(1).is_some_and(|id| id & 12 == 0);
    let mut number = if is_second { 2 } else { 0 };
    let size = system.sequences() * SEQUENCE;
    let mut before = None;
    for channel in frame.chunks_exact(size).take(system.channels) {
        // If the details are lost, those of another channel are the same.
        let Some(format) = Format::find(channel, system).or(before) else {
            return out;
        };
        let halves = channel.chunks_exact(size / 2);
        if format.has_12_bits {
            for (half, sequences) in halves.enumerate() {
                if number < format.tracks {
                    let data = with_12_bits(sequences, &format);
                    out.push(Sound {
                        number,
                        rate: format.rate,
                        is_unused: half == 1 && is_silent(&data),
                        data,
                    });
                }
                number += 1;
            }
        } else {
            if number < format.tracks {
                let mut data = vec![0; format.samples * 4];
                for (side, sequences) in halves.enumerate() {
                    with_16_bits(sequences, side, &mut data);
                }
                out.push(Sound {
                    number,
                    rate: format.rate,
                    is_unused: false,
                    data,
                });
            }
            number += 1;
        }
        before = Some(format);
    }
    out
}

/// Where a sample is in half of a channel, if it has so many bytes together with
/// what is next to it.
fn place(sample: usize, sequences: usize, bytes: usize) -> Option<usize> {
    // As many samples as there are blocks are spread over all of them.
    let row = sequences * 9;
    let third = sample % 3;
    let sequence = (sample / 3 + 2 * third) % sequences;
    let block = 3 * third + sample % row / (row / 3);
    let byte = 8 + sample / row * bytes;
    let place = sequence * SEQUENCE + sound_block(block) + byte;
    (byte + bytes <= BLOCK).then_some(place)
}

fn with_16_bits(half: &[u8], side: usize, data: &mut [u8]) {
    let sequences = half.len() / SEQUENCE;
    for (number, sample) in data.chunks_exact_mut(4).enumerate() {
        let Some(at) = place(number, sequences, 2) else {
            break;
        };
        let value = i16::from_be_bytes([half[at], half[at + 1]]);
        // This stands for one that is lost.
        let value = if value == i16::MIN { 0 } else { value };
        sample[side * 2..side * 2 + 2].copy_from_slice(&value.to_le_bytes());
    }
}

fn with_12_bits(half: &[u8], format: &Format) -> Vec<u8> {
    let sequences = half.len() / SEQUENCE;
    let mut data = vec![0; format.samples * 4];
    for (number, sample) in data.chunks_exact_mut(4).enumerate() {
        let Some(at) = place(number, sequences, 3) else {
            break;
        };
        let [left, right, low] = [half[at], half[at + 1], half[at + 2]].map(u16::from);
        let (left, right) = (left << 4 | low >> 4, right << 4 | low & 15);
        sample[..2].copy_from_slice(&expand(left).to_le_bytes());
        sample[2..].copy_from_slice(&expand(right).to_le_bytes());
    }
    data
}

/// Makes 16 bits of 12. Loud samples have less precision.
fn expand(value: u16) -> i16 {
    // This stands for one that is lost.
    if value == 0x800 {
        return 0;
    }
    let value = i32::from((value << 4) as i16 >> 4);
    let part = value >> 8 & 15;
    let out = match part {
        2..8 => (value - 256 * (part - 1)) << (part - 1),
        8..14 => ((value + 256 * (14 - part) + 1) << (14 - part)) - 1,
        _ => value,
    };
    out as i16
}

/// Whether there is nothing but the noise of the smallest step.
fn is_silent(data: &[u8]) -> bool {
    let mut samples = data.chunks_exact(2);
    samples.all(|sample| matches!(i16::from_le_bytes([sample[0], sample[1]]), -1..=1))
}

/// Which tracks the sound of a video track belongs to. If the sample rate changes, as
/// it can between two recordings on a tape, what follows is another track.
#[derive(Default)]
pub(crate) struct SoundTracks(Vec<(usize, u32, usize)>);

impl SoundTracks {
    /// Returns the track of some sound, which may be new. Sound that is not used has
    /// none.
    pub fn find(&mut self, sound: &Sound, tracks: &mut Vec<Track>) -> Option<usize> {
        let is_same =
            |known: &&(usize, u32, usize)| (known.0, known.1) == (sound.number, sound.rate);
        if let Some(known) = self.0.iter().find(is_same) {
            return Some(known.2);
        }
        if sound.is_unused {
            return None;
        }
        self.0.push((sound.number, sound.rate, tracks.len()));
        tracks.push(Track {
            id: sound.number as u32 + 1,
            codec: Codec::Pcm,
            audio: Some(AudioInfo {
                channels: 2,
                sample_rate: sound.rate,
                pcm: Some(PcmFormat {
                    bits: 16,
                    is_float: false,
                    is_signed: true,
                    is_big_endian: false,
                }),
            }),
            ..Track::default()
        });
        Some(tracks.len() - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_of_samples() {
        // The first block with sound of the first sequence has these samples.
        for (sequences, first) in [(5, [0, 45, 90]), (6, [0, 54, 108])] {
            for (index, sample) in first.into_iter().enumerate() {
                let expected = Some(488 + 2 * index);
                assert_eq!(place(sample, sequences, 2), expected);
            }
            // No two samples are at the same place, and they fill all blocks.
            let count = sequences * 9 * 36;
            let places = (0..count).map(|sample| place(sample, sequences, 2).unwrap());
            let places: std::collections::BTreeSet<_> = places.collect();
            assert_eq!(places.len(), count);
            assert_eq!(place(count, sequences, 2), None);
        }
        assert_eq!(place(5, 5, 2), Some(sound_block(6) + 8));
        assert_eq!(place(1, 5, 2), Some(2 * SEQUENCE + sound_block(3) + 8));
    }

    #[test]
    fn samples_of_12_bits() {
        let values = [0, 1, 0xfff, 0x1ff, 0x200, 0x7ff, 0x801, 0xe00, 0xdff, 0x800];
        let expected = [0, 1, -1, 511, 512, 32704, -32641, -512, -513, 0];
        assert_eq!(values.map(expand), expected);
        // Larger ones never become smaller.
        let all: Vec<_> = (0x801..=0xfff).chain(0..0x800).map(expand).collect();
        assert!(all.is_sorted());
    }
}
