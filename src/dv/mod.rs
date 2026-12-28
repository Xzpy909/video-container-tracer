//! DV without a container (`.dv`, `.dif`), as programs copy it from a camera.
//!
//! The file has one frame after the other, all of the same size. Each has the sound
//! for its time in it.

mod frame;
mod sound;

use std::collections::VecDeque;
use std::io::{Read, Seek};

use crate::source::Source;
use crate::{Codec, Error, Packet, Result, Track};
pub(crate) use frame::{HEADER, System, is_start};
pub(crate) use sound::{Sound, SoundTracks, sounds};

/// How much to search at once for the next frame.
const PART: usize = 64 << 10;

/// How many frames to look at when opening, to find the tracks with sound. They are
/// all over the file.
const SAMPLES: u64 = 24;

pub(crate) struct Demuxer<R> {
    source: Source<R>,
    /// Where the first frame is, and what it is like.
    start: u64,
    system: System,
    /// Of the last frame.
    current: System,
    position: u64,
    tracks: Vec<Track>,
    sounds: SoundTracks,
    packets: VecDeque<Packet>,
    /// `None` for all.
    selected: Option<Vec<usize>>,
    duration: i64,
}

/// A frame in the file.
struct Frame {
    offset: u64,
    system: System,
    is_damaged: bool,
    data: Vec<u8>,
}

/// Whether a file starts with DV.
pub(crate) fn detect(start: &[u8]) -> bool {
    is_start(start)
}

/// Whether DV starts somewhere in the data.
pub(crate) fn detect_later(start: &[u8]) -> bool {
    frame::find_start(start).is_some()
}

/// The packet for the video of a frame.
fn video_packet(frame: Frame, time: i64) -> Packet {
    Packet {
        track: 0,
        time: Some(time),
        decode_time: None,
        duration: Some(frame.system.time(1)),
        trim_start: 0,
        trim_end: 0,
        is_key: true,
        is_damaged: frame.is_damaged,
        offset: frame.offset,
        data: frame.data,
    }
}

/// The packet for sound that comes with a packet of video.
pub(crate) fn sound_packet(sound: Sound, track: usize, video: &Packet) -> Packet {
    Packet {
        track,
        // Cameras do not record exactly the right number of samples, but those of a
        // frame always belong to its picture.
        time: video.time,
        decode_time: None,
        duration: Some(sound.duration()),
        trim_start: 0,
        trim_end: 0,
        is_key: true,
        is_damaged: video.is_damaged,
        offset: video.offset,
        data: sound.data,
    }
}

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(mut source: Source<R>) -> Result<Demuxer<R>> {
        let invalid = Error::Invalid("there are no frames");
        let Some(start) = find_frame(&mut source, 0)? else {
            return Err(invalid);
        };
        let mut data = vec![0; HEADER];
        source.read_at(start, &mut data)?;
        let system = System::find(&data, None).ok_or(Error::Invalid("DV"))?;
        let count = (source.length() - start) / system.size() as u64;
        let mut demuxer = Demuxer {
            source,
            start,
            system,
            current: system,
            position: start,
            tracks: vec![Track {
                codec: Codec::Dv,
                ..Track::default()
            }],
            sounds: SoundTracks::default(),
            packets: VecDeque::new(),
            selected: None,
            duration: system.time(count),
        };
        let Some(first) = demuxer.next_frame()? else {
            return Err(invalid);
        };
        demuxer.tracks[0].video = Some(system.info(&first.data));
        for number in 0..SAMPLES.min(count) {
            let frame = number * count / SAMPLES.min(count);
            demuxer.position = start + frame * system.size() as u64;
            if let Some(frame) = demuxer.next_frame()? {
                for sound in sounds(&frame.data, &frame.system) {
                    demuxer.sounds.find(&sound, &mut demuxer.tracks);
                }
            }
        }
        demuxer.go_to(start);
        Ok(demuxer)
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn duration(&self) -> Option<i64> {
        Some(self.duration)
    }

    pub fn select(&mut self, tracks: &[usize]) {
        self.packets.retain(|packet| tracks.contains(&packet.track));
        self.selected = Some(tracks.to_vec());
    }

    fn is_selected(&self, track: usize) -> bool {
        let selected = self.selected.as_ref();
        selected.is_none_or(|tracks| tracks.contains(&track))
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while self.packets.is_empty() && self.selected.as_ref().is_none_or(|all| !all.is_empty()) {
            let Some(frame) = self.next_frame()? else {
                break;
            };
            let has_sound = self.selected.as_ref().is_none_or(|all| all[..] != [0]);
            let sounds = match has_sound {
                true => sounds(&frame.data, &frame.system),
                false => Vec::new(),
            };
            let time = self.time_of(&frame);
            let video = video_packet(frame, time);
            let mut packets = Vec::new();
            for sound in sounds {
                if let Some(track) = self.sounds.find(&sound, &mut self.tracks) {
                    packets.push(sound_packet(sound, track, &video));
                }
            }
            packets.insert(0, video);
            packets.retain(|packet| self.is_selected(packet.track));
            self.packets.extend(packets);
        }
        Ok(self.packets.pop_front())
    }

    /// The time follows from the place in the file, so that it is the same after
    /// seeking.
    fn time_of(&self, frame: &Frame) -> i64 {
        let size = self.system.size() as u64;
        let distance = frame.offset - self.start;
        if frame.system == self.system {
            return self.system.time((distance + size / 2) / size);
        }
        // All systems with the same bit rate have nearly as many bytes per second.
        let part = i128::from(distance % size) * i128::from(self.system.time(1));
        self.system.time(distance / size) + (part / i128::from(size)) as i64
    }

    fn go_to(&mut self, position: u64) {
        self.position = position;
        self.current = self.system;
        self.packets.clear();
    }

    /// The start of a frame, if there is one at a position.
    fn header_at(&mut self, position: u64) -> Result<Option<[u8; HEADER]>> {
        let mut header = [0; HEADER];
        let count = self.source.read_at(position, &mut header)?;
        Ok(Some(header).filter(|header| is_start(&header[..count])))
    }

    /// Reads the frame at the current position, or the next one if there is
    /// something else.
    fn next_frame(&mut self) -> Result<Option<Frame>> {
        let mut after = self.position + self.current.size() as u64;
        let mut header = self.header_at(self.position)?;
        // One without a header is still a frame if the next one is at its place.
        if header.is_none() && after != self.source.length() && self.header_at(after)?.is_none() {
            let next = find_frame(&mut self.source, self.position + 1)?;
            self.position = next.unwrap_or(self.source.length());
            after = self.position + self.current.size() as u64;
            header = self.header_at(self.position)?;
        }
        let system = header.and_then(|header| System::find(&header, Some(self.current)));
        if let Some(system) = system.filter(|&system| system != self.current) {
            let new = self.position + system.size() as u64;
            // Damage can look like a change.
            if self.header_at(new)?.is_some() || self.header_at(after)?.is_none() {
                self.current = system;
            }
        }
        let mut data = vec![0; self.current.size()];
        let count = self.source.read_at(self.position, &mut data)?;
        if count < data.len() {
            self.position = self.source.length();
            return Ok(None);
        }
        let offset = self.position;
        self.position += count as u64;
        Ok(Some(Frame {
            offset,
            system: self.current,
            is_damaged: header.is_none(),
            data,
        }))
    }

    pub fn seek(&mut self, time: i64) -> Result<()> {
        let size = self.system.size() as u64;
        // One more than the number of the frame, so that rounding does not matter.
        let duration = self.system.time(1_000_000) as u64 / 1_000_000;
        let count = (self.source.length() - self.start) / size;
        let number = (time.max(0) as u64 / duration + 1).min(count);
        let mut before = number;
        // Usually the first or second one is right. With damaged parts it can be
        // further away.
        for step in 0.. {
            before = before.saturating_sub(1 << step.min(40));
            self.go_to(self.start + before * size);
            let mut best = None;
            while let Some(frame) = self.next_frame()? {
                if self.time_of(&frame) > time {
                    break;
                }
                best = Some((frame.offset, frame.system));
            }
            if let Some((offset, system)) = best {
                self.go_to(offset);
                self.current = system;
                return Ok(());
            }
            if before == 0 {
                break;
            }
        }
        self.go_to(self.start);
        Ok(())
    }
}

/// Finds the next frame from a position on.
fn find_frame<R: Read + Seek>(source: &mut Source<R>, mut position: u64) -> Result<Option<u64>> {
    let mut data = vec![0; PART];
    loop {
        let count = source.read_at(position, &mut data)?;
        if let Some(at) = frame::find_start(&data[..count]) {
            return Ok(Some(position + at as u64));
        }
        if count < data.len() {
            return Ok(None);
        }
        position += (PART - HEADER + 1) as u64;
    }
}
