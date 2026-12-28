//! What only program streams have: uncompressed sound as on DVDs, and the
//! subtitles of DVDs, Super Video CDs and China Video Discs.

use std::collections::VecDeque;

use super::{Frame, Mark, duration_of};
use crate::{AudioInfo, Codec, PcmFormat};

/// Reads uncompressed sound, and puts the bytes of each sample together.
///
/// The parts start with 2 bytes that tell where the first frame starts, and 3
/// bytes about the format. A frame has 1/600 seconds.
#[derive(Default)]
pub(super) struct PcmFramer {
    mark: Option<Mark>,
    unit: Vec<u8>,
    /// What is left from the last part, because more belongs to it.
    rest: Vec<u8>,
    /// Whether the next part continues after `rest`.
    is_synced: bool,
    format: Option<Format>,
    pub info: Option<AudioInfo>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Format {
    bits: usize,
    sample_rate: u32,
    channels: usize,
}

impl Format {
    fn parse(byte: u8) -> Option<Format> {
        Some(Format {
            bits: *[16, 20, 24].get(usize::from(byte >> 6))?,
            sample_rate: [48000, 96000, 44100, 32000][usize::from(byte >> 4 & 3)],
            channels: usize::from(byte & 7) + 1,
        })
    }

    /// How many samples are stored together, of all channels in turn.
    fn group(&self) -> usize {
        if self.channels == 1 { 2 } else { 4 }
    }

    /// Size of the smallest part with whole samples of all channels.
    fn block(&self) -> usize {
        match self.bits {
            16 => 2 * self.channels,
            bits => {
                let samples = match self.channels {
                    1 | 2 | 4 => self.group(),
                    8 => 2 * self.group(),
                    channels => self.group() * channels,
                };
                samples * bits / 8
            }
        }
    }

    /// How long some bytes last.
    fn duration(&self, bytes: usize) -> i64 {
        let samples = bytes * 8 / (self.bits * self.channels);
        duration_of(samples as u32, self.sample_rate).unwrap_or(0)
    }

    /// Of 20 and 24 bits, the first 16 bits of the samples in a group come first,
    /// and then the rest of each. 20 bits become 24.
    fn unpack(&self, data: Vec<u8>) -> Vec<u8> {
        if self.bits == 16 {
            return data;
        }
        let mut out = Vec::with_capacity(data.len() * 24 / self.bits);
        for group in data.chunks_exact(self.group() * self.bits / 8) {
            let (high, low) = group.split_at(2 * self.group());
            for (index, high) in high.chunks_exact(2).enumerate() {
                let low = match (self.bits, index % 2) {
                    (24, _) => low[index],
                    (_, 0) => low[index / 2] & 0xf0,
                    _ => low[index / 2] << 4,
                };
                out.extend([high[0], high[1], low]);
            }
        }
        out
    }
}

impl PcmFramer {
    pub fn start(&mut self, mark: Mark) {
        self.mark = Some(mark);
        self.unit.clear();
    }

    pub fn push(&mut self, data: &[u8]) {
        self.unit.extend(data);
    }

    pub fn gap(&mut self) {
        self.mark = None;
        self.unit.clear();
        self.rest.clear();
        self.is_synced = false;
    }

    pub fn finish(&mut self, frames: &mut VecDeque<Frame>) {
        let unit = std::mem::take(&mut self.unit);
        let mark = self.mark.take();
        let Some((mark, (&[high, low, _, format, _], samples))) =
            mark.zip(unit.split_first_chunk())
        else {
            return;
        };
        let Some(format) = Format::parse(format) else {
            return self.gap();
        };
        // This counts from the last byte of the number itself.
        let first = usize::from(u16::from_be_bytes([high, low])).checked_sub(4);
        let first = first.filter(|&first| first < samples.len());
        let block = format.block();
        // Some programs always write that it starts at once.
        let is_aligned = |first: usize| first == 0 || (self.rest.len() + first) % block == 0;
        let mut samples = samples;
        let mut start = first;
        if self.format != Some(format) || !self.is_synced || !first.is_none_or(is_aligned) {
            // A frame starts with a whole block.
            let Some(first) = first else {
                return self.gap();
            };
            self.rest.clear();
            samples = &samples[first % block..];
            start = Some(first - first % block);
        }
        self.format = Some(format);
        self.is_synced = true;
        // The time is for the first frame, and there can be something before it.
        let delay = start.map_or(0, |start| -format.duration(self.rest.len() + start));
        let mut data = std::mem::take(&mut self.rest);
        data.extend(samples);
        self.rest = data.split_off(data.len() - data.len() % block);
        if data.is_empty() {
            return;
        }
        self.info = Some(AudioInfo {
            channels: format.channels as u32,
            sample_rate: format.sample_rate,
            pcm: Some(PcmFormat {
                bits: if format.bits == 16 { 16 } else { 24 },
                is_float: false,
                is_signed: true,
                is_big_endian: true,
            }),
        });
        frames.push_back(Frame {
            is_key: true,
            delay,
            duration: Some(format.duration(data.len())),
            ..Frame::new(mark, format.unpack(data))
        });
    }
}

/// Joins the parts of a subtitle.
///
/// On Super Video CDs, each part starts with its number, with the highest bit
/// for the last one, and the number of the subtitle in 2 bytes. On the others,
/// only the first part has a time, and starts with the size of all.
pub(super) struct SubpictureFramer {
    codec: Codec,
    mark: Option<Mark>,
    unit: Vec<u8>,
    /// What there is of a subtitle, and the number of the next part.
    subtitle: Option<(Frame, u8)>,
}

impl SubpictureFramer {
    pub fn has(codec: Codec) -> bool {
        use Codec::*;
        matches!(codec, DvdSubtitle | SvcdSubtitle | CvdSubtitle)
    }

    pub fn new(codec: Codec) -> SubpictureFramer {
        SubpictureFramer {
            codec,
            mark: None,
            unit: Vec::new(),
            subtitle: None,
        }
    }

    pub fn start(&mut self, mark: Mark) {
        self.mark = Some(mark);
        self.unit.clear();
    }

    pub fn push(&mut self, data: &[u8]) {
        self.unit.extend(data);
    }

    pub fn gap(&mut self) {
        if let Some((subtitle, _)) = &mut self.subtitle {
            subtitle.is_damaged = true;
        }
    }

    pub fn finish(&mut self, frames: &mut VecDeque<Frame>) {
        let unit = std::mem::take(&mut self.unit);
        let Some(mark) = self.mark.take() else {
            return;
        };
        let (number, is_last, data) = match (self.codec, &unit[..]) {
            (Codec::SvcdSubtitle, [number, _, _, data @ ..]) => {
                (number & 0x7f, Some(number & 0x80 != 0), data)
            }
            (Codec::SvcdSubtitle, _) => return,
            (_, data) => (u8::from(mark.presentation.is_none()), None, data),
        };
        if data.is_empty() {
            return;
        }
        if number == 0 {
            self.end(frames);
            let mut frame = Frame::new(mark, data.to_vec());
            frame.is_key = true;
            self.subtitle = Some((frame, 1));
        } else if let Some((subtitle, next)) = &mut self.subtitle {
            subtitle.data.extend(data);
            if is_last.is_some() {
                subtitle.is_damaged |= *next != number;
                *next = number.wrapping_add(1) & 0x7f;
            }
        }
        let Some((subtitle, _)) = &mut self.subtitle else {
            return;
        };
        let size = subtitle
            .data
            .first_chunk()
            .map(|&size| u16::from_be_bytes(size));
        let size = size.map_or(usize::MAX, usize::from);
        if is_last.unwrap_or(subtitle.data.len() >= size) {
            // On a DVD, the rest is filler. In the subtitles of a CVD, there is
            // something after what the size counts.
            if self.codec == Codec::DvdSubtitle {
                subtitle.data.truncate(size);
            }
            // There is nothing in it.
            if size > 0 {
                frames.extend(self.subtitle.take().map(|(subtitle, _)| subtitle));
            }
            self.subtitle = None;
        }
    }

    pub fn end(&mut self, frames: &mut VecDeque<Frame>) {
        if let Some((mut subtitle, _)) = self.subtitle.take() {
            subtitle.is_damaged = true;
            frames.push_back(subtitle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_of_24_and_20_bits() {
        let format = Format::parse(0x81).unwrap();
        assert_eq!(format.block(), 12);
        let data = vec![1, 2, 4, 5, 7, 8, 10, 11, 3, 6, 9, 12];
        assert_eq!(format.unpack(data), (1..=12).collect::<Vec<u8>>());
        let format = Format::parse(0x41).unwrap();
        let data = vec![1, 2, 4, 5, 7, 8, 10, 11, 0x36, 0x9c];
        let expected = [1, 2, 0x30, 4, 5, 0x60, 7, 8, 0x90, 10, 11, 0xc0];
        assert_eq!(format.unpack(data), expected);
    }

    /// Sound in parts that do not end with a sample.
    #[test]
    fn sound_across_parts() {
        let sound: Vec<u8> = (0..=255).cycle().take(3200).collect();
        // Frames of 80 samples with 4 bytes.
        for size in [101, 320, 322, 700] {
            for skipped in [0, 1] {
                let mut framer = PcmFramer::default();
                let mut frames = VecDeque::new();
                for (index, part) in sound.chunks(size).enumerate().skip(skipped) {
                    let next = (index * size).next_multiple_of(320);
                    let first = next - index * size;
                    let first = if first < part.len() { first + 4 } else { 0 };
                    framer.start(Mark {
                        presentation: (first > 0).then_some(next as u64 / 320 * 150),
                        ..Mark::default()
                    });
                    framer.push(&(first as u16).to_be_bytes());
                    framer.push(&[0, 1, 0x80]);
                    framer.push(part);
                    framer.finish(&mut frames);
                }
                let all: Vec<u8> = frames.iter().flat_map(|f| f.data.clone()).collect();
                assert!(sound.ends_with(&all) && all.len() + 2 * size + 320 >= sound.len());
                let mut position = sound.len() - all.len();
                for frame in frames {
                    if let Some(time) = frame.presentation {
                        let time = time as i64 * 100_000 / 9 + frame.delay;
                        let expected = position as i64 / 4 * 1_000_000 / 48;
                        assert!((time - expected).abs() < 20, "{time} {expected}");
                    }
                    position += frame.data.len();
                }
            }
        }
    }

    fn subtitles(codec: Codec, parts: &[(Option<u64>, &[u8])]) -> Vec<(Vec<u8>, bool)> {
        let mut framer = SubpictureFramer::new(codec);
        let mut frames = VecDeque::new();
        for &(presentation, data) in parts {
            framer.start(Mark {
                presentation,
                ..Mark::default()
            });
            framer.push(data);
            framer.finish(&mut frames);
        }
        framer.end(&mut frames);
        let result = frames.into_iter().map(|f| (f.data, f.is_damaged));
        result.collect()
    }

    #[test]
    fn parts_of_subtitles() {
        let found = subtitles(
            Codec::DvdSubtitle,
            &[
                (None, &[9, 9]),
                (Some(1), &[0, 6, 1, 2]),
                (None, &[3, 4, 0xff]),
                (Some(2), &[0, 6, 1]),
                (Some(3), &[0, 3, 1]),
            ],
        );
        let expected = [
            (vec![0, 6, 1, 2, 3, 4], false),
            (vec![0, 6, 1], true),
            (vec![0, 3, 1], false),
        ];
        assert_eq!(found, expected);
        let found = subtitles(
            Codec::SvcdSubtitle,
            &[
                (Some(1), &[0, 0, 0, 0, 4]),
                (None, &[0x81, 0, 0, 1, 2]),
                (Some(2), &[0, 0, 1, 0, 4]),
                (None, &[0x82, 0, 1, 1, 2]),
            ],
        );
        assert_eq!(found, [(vec![0, 4, 1, 2], false), (vec![0, 4, 1, 2], true)]);
    }
}
