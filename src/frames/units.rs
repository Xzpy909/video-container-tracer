//! Contents that the container divides already, such as subtitles.

use std::collections::VecDeque;

use super::{Frame, Mark, duration_of, has_only_keys};
use crate::{AudioInfo, Codec, PcmFormat};

pub(super) struct UnitFramer {
    codec: Codec,
    /// The unit that has started.
    mark: Option<Mark>,
    data: Vec<u8>,
    is_damaged: bool,
    /// The start of a display set of PGS.
    display_set: Option<Frame>,
    pub info: Option<AudioInfo>,
}

impl UnitFramer {
    pub fn new(codec: Codec) -> UnitFramer {
        UnitFramer {
            codec,
            mark: None,
            data: Vec::new(),
            is_damaged: false,
            display_set: None,
            info: None,
        }
    }

    pub fn start(&mut self, mark: Mark, frames: &mut VecDeque<Frame>) {
        self.finish(frames);
        self.mark = Some(mark);
    }

    pub fn push(&mut self, data: &[u8]) {
        if self.mark.is_some() {
            self.data.extend(data);
        }
    }

    pub fn gap(&mut self) {
        self.is_damaged = self.mark.is_some() || self.display_set.is_some();
    }

    pub fn finish(&mut self, frames: &mut VecDeque<Frame>) {
        let data = std::mem::take(&mut self.data);
        let is_damaged = std::mem::take(&mut self.is_damaged);
        let Some(mark) = self.mark.take().filter(|_| !data.is_empty()) else {
            return;
        };
        let frame = Frame {
            is_key: has_only_keys(self.codec) || mark.is_random_access,
            is_damaged,
            ..Frame::new(mark, data)
        };
        match self.codec {
            Codec::Pcm => frames.extend(self.pcm(frame)),
            Codec::Opus => self.opus(frame, frames),
            Codec::Pgs => self.pgs(frame, frames),
            _ => frames.push_back(frame),
        }
    }

    pub fn end(&mut self, frames: &mut VecDeque<Frame>) {
        self.finish(frames);
        frames.extend(self.take_display_set());
    }

    /// Takes the header of sound on Blu-ray discs away, and puts the channels
    /// into the usual order.
    fn pcm(&mut self, mut frame: Frame) -> Option<Frame> {
        // Where each channel goes. There is always an even number of them in the
        // file, so the last one can be empty.
        const LAYOUTS: [&[usize]; 12] = [
            &[],
            &[0],
            &[],
            &[0, 1],
            &[0, 1, 2],
            &[0, 1, 2],
            &[0, 1, 2, 3],
            &[0, 1, 2, 3],
            &[0, 1, 2, 3, 4],
            &[0, 1, 2, 4, 5, 3],
            &[0, 1, 2, 5, 3, 4, 6],
            &[0, 1, 2, 6, 4, 5, 7, 3],
        ];
        let (&[_, _, first, second], samples) = frame.data.split_first_chunk()?;
        let places = LAYOUTS.get(usize::from(first >> 4))?;
        let sample_rate = match first & 15 {
            1 => 48000,
            4 => 96000,
            5 => 192_000,
            _ => return None,
        };
        // 20 bits are stored in 24.
        let size = match second >> 6 {
            1 => 2,
            2 | 3 => 3,
            _ => return None,
        };
        let channels = places.len();
        if channels == 0 {
            return None;
        }
        let stored = channels.next_multiple_of(2) * size;
        let count = samples.len() / stored;
        if count == 0 {
            return None;
        }
        let mut data = vec![0; count * channels * size];
        let all = samples.chunks_exact(stored);
        for (from, to) in all.zip(data.chunks_exact_mut(channels * size)) {
            for (sample, place) in from.chunks_exact(size).zip(*places) {
                to[place * size..][..size].copy_from_slice(sample);
            }
        }
        self.info = Some(AudioInfo {
            channels: channels as u32,
            sample_rate,
            pcm: Some(PcmFormat {
                bits: size as u32 * 8,
                is_float: false,
                is_signed: true,
                is_big_endian: true,
            }),
        });
        frame.duration = duration_of(count as u32, sample_rate);
        frame.data = data;
        Some(frame)
    }

    /// Divides several packets of Opus, each with a header before it, as in the
    /// draft for Opus in MPEG-TS.
    fn opus(&mut self, unit: Frame, frames: &mut VecDeque<Frame>) {
        let mut rest = &unit.data[..];
        let mut delay = Some(0);
        while let Some((packet, trims, after)) = opus_packet(rest) {
            rest = after;
            let Some(samples) = opus_samples(packet) else {
                continue;
            };
            let duration = duration_of(samples, 48000).unwrap_or(0);
            let trims = trims.map(|trim| duration_of(trim.into(), 48000).unwrap_or(0));
            let is_first = delay == Some(0);
            frames.push_back(Frame {
                delay: delay.unwrap_or(0),
                decoding: unit.decoding.filter(|_| is_first),
                duration: Some(duration),
                trim_start: trims[0],
                trim_end: trims[1],
                data: packet.to_vec(),
                ..unit.clone()
            });
            delay = delay.map(|delay| delay + duration);
        }
    }

    /// Joins the segments of a subtitle.
    fn pgs(&mut self, unit: Frame, frames: &mut VecDeque<Frame>) {
        const START: u8 = 0x16;
        const END: u8 = 0x80;
        if unit.data[0] == START {
            // The one before has no end.
            frames.extend(self.take_display_set());
        }
        // The last of the segments, which start with their type and size.
        let mut last = 0;
        let mut rest = &unit.data[..];
        while let Some((&[kind, high, low], after)) = rest.split_first_chunk() {
            last = kind;
            let size = usize::from(u16::from_be_bytes([high, low]));
            rest = after.get(size..).unwrap_or(&[]);
        }
        match &mut self.display_set {
            Some(set) => {
                set.data.extend(unit.data);
                set.is_damaged |= unit.is_damaged;
            }
            None => self.display_set = Some(unit),
        }
        if last == END {
            frames.extend(self.display_set.take());
        }
    }

    fn take_display_set(&mut self) -> Option<Frame> {
        let mut set = self.display_set.take()?;
        set.is_damaged = true;
        Some(set)
    }
}

/// Reads the header before a packet of Opus. Returns the packet, how many
/// samples to throw away at its start and end, and what comes after it.
fn opus_packet(data: &[u8]) -> Option<(&[u8], [u16; 2], &[u8])> {
    let (&[first, flags], mut rest) = data.split_first_chunk()?;
    if first != 0x7f || flags & 0xe0 != 0xe0 {
        return None;
    }
    let mut size = 0;
    loop {
        let (&byte, after) = rest.split_first()?;
        size += usize::from(byte);
        rest = after;
        if byte < 255 {
            break;
        }
    }
    let mut trims = [0; 2];
    for (trim, flag) in trims.iter_mut().zip([0x10, 8]) {
        if flags & flag != 0 {
            let (&bytes, after) = rest.split_first_chunk()?;
            *trim = u16::from_be_bytes(bytes) & 0x1fff;
            rest = after;
        }
    }
    if flags & 4 != 0 {
        let (&count, after) = rest.split_first()?;
        rest = after.get(count.into()..)?;
    }
    let (packet, after) = rest.split_at_checked(size)?;
    Some((packet, trims, after))
}

/// How many samples a packet of Opus has, at 48 kHz (RFC 6716, section 3.1).
pub(crate) fn opus_samples(packet: &[u8]) -> Option<u32> {
    let first = *packet.first()?;
    let frame = match first >> 3 {
        config @ 0..12 => [480, 960, 1920, 2880][usize::from(config & 3)],
        config @ 12..16 => [480, 960][usize::from(config & 1)],
        config => [120, 240, 480, 960][usize::from(config & 3)],
    };
    let count = match first & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u32::from(packet.get(1)? & 63),
    };
    Some(frame * count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(codec: Codec, units: &[&[u8]]) -> Vec<Frame> {
        let mut framer = UnitFramer::new(codec);
        let mut frames = VecDeque::new();
        for (time, unit) in (1..).zip(units) {
            let mark = Mark {
                presentation: Some(time),
                ..Mark::default()
            };
            framer.start(mark, &mut frames);
            framer.push(unit);
        }
        framer.end(&mut frames);
        frames.into()
    }

    #[test]
    fn channels_of_blu_ray_sound() {
        // 7.1 with 16 bits.
        let mut unit = vec![0, 16, 0xb1, 0x40];
        unit.extend((0..16).flat_map(|n: u8| [n, 0xaa]));
        let frames = frames(Codec::Pcm, &[&unit]);
        let order: Vec<u8> = frames[0].data.iter().step_by(2).copied().collect();
        assert_eq!(order[..8], [0, 1, 2, 7, 4, 5, 3, 6]);
        assert_eq!(order[8..], [8, 9, 10, 15, 12, 13, 11, 14]);
        assert_eq!(frames[0].duration, Some(41_667));

        // Mono with 24 bits, with an empty channel.
        let unit = [0, 6, 0x11, 0xc0, 1, 2, 3, 0, 0, 0];
        let frames = super::tests::frames(Codec::Pcm, &[&unit]);
        assert_eq!(frames[0].data, [1, 2, 3]);
    }

    #[test]
    fn subtitles_are_joined() {
        let start: &[u8] = &[0x16, 0, 1, 9];
        let end: &[u8] = &[0x80, 0, 0];
        let both: &[u8] = &[0x17, 0, 0, 0x80, 0, 0];
        let frames = frames(Codec::Pgs, &[start, end, start, both, start, start, end]);
        let times: Vec<_> = frames.iter().map(|f| f.presentation.unwrap()).collect();
        assert_eq!(times, [1, 3, 5, 6]);
        assert_eq!(frames[0].data, [start, end].concat());
        assert_eq!(frames[1].data, [start, both].concat());
        let damaged: Vec<_> = frames.iter().map(|f| f.is_damaged).collect();
        assert_eq!(damaged, [false, false, true, false]);
    }

    #[test]
    fn several_packets_of_opus() {
        // 20 ms, with trimming at both ends, and then 2 * 2.5 ms.
        let unit = [
            0x7f, 0xf8, 3, 0, 48, 0, 96, 0x98, 5, 6, 0x7f, 0xe0, 2, 0x81, 7, 0x7f, 0xe0, 9,
        ];
        let frames = frames(Codec::Opus, &[&unit]);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].data, [0x98, 5, 6]);
        assert_eq!(frames[0].duration, Some(20_000_000));
        assert_eq!(
            (frames[0].trim_start, frames[0].trim_end),
            (1_000_000, 2_000_000)
        );
        assert_eq!(frames[1].data, [0x81, 7]);
        assert_eq!(frames[1].delay, 20_000_000);
        assert_eq!(frames[1].duration, Some(5_000_000));
    }
}
