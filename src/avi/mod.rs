//! AVI, with the extensions of OpenDML for large files, and of DivX for
//! subtitles.
//!
//! The file consists of chunks, each with four letters and a size. Those with
//! headers come first. Then there is one for each picture and for some sound, and
//! at the end an index of these.

mod header;
mod index;
mod seek;
mod subtitles;
pub(crate) mod video;

use std::collections::VecDeque;
use std::io::{Read, Seek};

use crate::dv::{Sound, SoundTracks, System, sound_packet, sounds};
use crate::frames::{Framer, Mark, reduced};
use crate::lengths::Lengths;
use crate::source::Source;
use crate::windows::{Bitmap, Wave, video_codec};
use crate::{Codec, Error, Packet, Result, Track, TrackKind, VideoInfo};
use index::{Entry, Index, Parts, read};
use video::Video;

/// Tells AVI from other files.
pub(crate) fn detect(start: &[u8]) -> bool {
    // Some programs wrote another letter at the end.
    start.starts_with(b"RIFF") && matches!(start.get(8..12), Some(b"AVI " | b"AVI\x19"))
}

/// Larger parts of sound are divided.
const MAX_SOUND: u32 = 64 << 10;

/// How far apart tracks can be in time, in nanoseconds. If they are further apart
/// in the file, this goes back and forth between them.
const MAX_DISTANCE: i64 = 2_000_000_000;

/// How much earlier than the others subtitles should come.
const SUBTITLES_BEFORE: i64 = 3_000_000_000;

pub(crate) struct Demuxer<R> {
    source: Source<R>,
    tracks: Vec<Track>,
    /// For each track.
    streams: Vec<Stream>,
    packets: VecDeque<Packet>,
    /// The time of the last chunk that was read.
    now: i64,
    duration: Option<i64>,
    /// The track with DV that also has the sound, and the tracks of that.
    dv: Option<(usize, SoundTracks)>,
    /// Whether tracks that appear later are selected.
    selects_all: bool,
}

struct Stream {
    entries: Vec<Entry>,
    /// Whether it is known which entries are keys.
    has_keys: bool,
    /// Index of the next entry.
    next: usize,
    clock: Clock,
    contents: Contents,
    is_selected: bool,
    /// Whether to leave out what comes before a key packet.
    waits_for_key: bool,
    /// Leaves out what ends before this time.
    until: Option<i64>,
    /// The time of the entry with a number, for subtitles.
    peeked: Option<(usize, Option<i64>)>,
}

/// What to do with a chunk.
enum Contents {
    Video(Video, Option<Lengths>),
    /// Frames start anywhere.
    Sound(Box<Framer>),
    /// The chunk is a packet.
    Whole,
    Xsub,
    /// A subtitle file starts at a place in the chunk.
    File(usize),
    /// Sound in the chunks of a track with DV.
    InVideo,
}

/// Converts the units of a stream to nanoseconds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Clock {
    /// A unit lasts `scale / rate` seconds.
    pub scale: u32,
    pub rate: u32,
    /// How many bytes last a unit. If this is 0, a chunk does.
    pub size: u32,
    /// In the same units.
    pub start: u32,
}

impl Clock {
    /// The time after some units and bytes.
    fn time(&self, units: u64, bytes: u64) -> i64 {
        let units = i128::from(units) + i128::from(self.start);
        let size = i128::from(self.size.max(1));
        let scale = i128::from(self.scale) * 1_000_000_000;
        let divisor = i128::from(self.rate) * size;
        let time = (units * size + i128::from(bytes)) * scale + divisor / 2;
        i64::try_from(time / divisor).unwrap_or(i64::MAX)
    }

    /// How long some units last.
    fn duration(&self, units: u64) -> i64 {
        let clock = Clock { start: 0, ..*self };
        clock.time(units, 0)
    }
}

/// The sound in a frame of DV.
fn dv_sounds(data: &[u8]) -> Vec<Sound> {
    let system = System::find(data, None);
    let system = system.filter(|system| data.len() >= system.size());
    system.map_or(Vec::new(), |system| sounds(data, &system))
}

/// Finds out how the time goes on in a stream.
fn clock(header: &header::Stream, picture_time: u32, wave: Option<&Wave>) -> Clock {
    let mut clock = Clock {
        scale: header.scale,
        rate: header.rate,
        size: 0,
        start: header.start,
    };
    let Some(wave) = wave else {
        if clock.scale == 0 || clock.rate == 0 {
            (clock.scale, clock.rate) = (picture_time, 1_000_000);
        }
        if clock.scale == 0 {
            (clock.scale, clock.rate) = (1, 25);
        }
        return clock;
    };
    clock.size = header.sample_size;
    let is_usable = clock.scale > 0 && clock.rate > 0;
    let has_samples = wave.block > 0 && wave.info.sample_rate > 0;
    if wave.codec == Codec::Pcm && has_samples {
        // The start is in the units of the header.
        let start = match is_usable {
            true => {
                let start = u64::from(clock.start) * u64::from(clock.scale);
                let rate = u64::from(wave.info.sample_rate);
                start.saturating_mul(rate) / u64::from(clock.rate)
            }
            false => 0,
        };
        return Clock {
            scale: 1,
            rate: wave.info.sample_rate,
            size: wave.block,
            start: start.try_into().unwrap_or(0),
        };
    }
    if !is_usable {
        clock = Clock {
            scale: 1,
            rate: wave.bytes_per_second.max(1),
            size: 1,
            start: 0,
        };
    }
    clock
}

/// How many units of time each entry of sound lasts. Divides large ones.
fn divide_sound(entries: Vec<Entry>, clock: &Clock, wave: &Wave) -> Vec<Entry> {
    let mut out = Vec::with_capacity(entries.len());
    let mut units = 0;
    // The remaining bytes are counted too.
    let mut bytes = 0;
    for entry in entries {
        if clock.size == 0 {
            out.push(Entry { units, ..entry });
            // With a variable bit rate, the block is as long as the longest frame,
            // but there can be more than one in a chunk.
            const SMALLEST: u32 = 576;
            units += match wave.codec == Codec::Mp3 && wave.block >= SMALLEST {
                true => u64::from(entry.size.div_ceil(wave.block)),
                // Empty ones do not count.
                false => u64::from(entry.size > 0),
            };
            continue;
        }
        let largest = (MAX_SOUND / clock.size).max(1).saturating_mul(clock.size);
        let mut start = 0;
        loop {
            let size = (entry.size - start).min(largest);
            let is_last = start + size == entry.size;
            out.push(Entry {
                offset: entry.offset + u64::from(start),
                size,
                units: bytes / u64::from(clock.size),
                has_header: start == 0,
                is_cut: entry.is_cut && is_last,
                ..entry
            });
            bytes += u64::from(size);
            start += size;
            if is_last {
                break;
            }
        }
    }
    out
}

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(mut source: Source<R>) -> Result<Demuxer<R>> {
        let parts = Parts::find(&mut source)?;
        let (at, size) = parts.headers.ok_or(Error::Invalid("hdrl"))?;
        let headers = header::parse(&read(&mut source, at, size)?);
        if headers.streams.is_empty() {
            return Err(Error::Invalid("there are no tracks"));
        }
        let index = Index::find(&mut source, &parts, &headers.streams)?;
        let mut demuxer = Demuxer {
            source,
            tracks: Vec::new(),
            streams: Vec::new(),
            packets: VecDeque::new(),
            now: i64::MIN,
            duration: None,
            dv: None,
            selects_all: true,
        };
        let has_sound = headers.streams.iter().any(|stream| &stream.kind == b"auds");
        let is_together = |stream: &header::Stream| &stream.kind == b"iavs" || !has_sound;
        let together: Vec<bool> = headers.streams.iter().map(is_together).collect();
        for (header, entries) in headers.streams.into_iter().zip(index.entries) {
            let time = headers.picture_time;
            demuxer.add_stream(header, time, entries, index.has_flags)?;
        }
        demuxer.duration = demuxer.find_duration();
        let tracks = demuxer.tracks.iter().zip(together);
        let dv = tracks.map(|(track, is_together)| is_together && track.codec == Codec::Dv);
        if let Some(track) = dv.into_iter().position(|is_dv| is_dv) {
            demuxer.dv = Some((track, SoundTracks::default()));
            demuxer.find_dv_sound(track)?;
        }
        Ok(demuxer)
    }

    /// Looks for sound in some frames of DV from all over the file.
    fn find_dv_sound(&mut self, track: usize) -> Result<()> {
        const SAMPLES: usize = 24;
        let entries = &self.streams[track].entries;
        let filled: Vec<Entry> = entries
            .iter()
            .filter(|entry| entry.size > 0)
            .copied()
            .collect();
        let count = SAMPLES.min(filled.len());
        for number in 0..count {
            let data = self.contents_of(track, &filled[number * filled.len() / count])?;
            for sound in dv_sounds(&data) {
                self.dv_track(&sound);
            }
        }
        Ok(())
    }

    /// The track that sound in DV belongs to, which may be new.
    fn dv_track(&mut self, sound: &Sound) -> Option<usize> {
        let (video, sounds) = self.dv.as_mut()?;
        let track = sounds.find(sound, &mut self.tracks)?;
        if track == self.streams.len() {
            self.tracks[track].id = *video as u32;
            self.streams.push(Stream {
                entries: Vec::new(),
                has_keys: false,
                next: 0,
                clock: self.streams[*video].clock,
                contents: Contents::InVideo,
                is_selected: self.selects_all,
                waits_for_key: false,
                until: None,
                peeked: None,
            });
        }
        Some(track)
    }

    /// Whether the chunks of a track are needed, for itself or for the sound in it.
    fn is_needed(&self, track: usize) -> bool {
        let is_dv = self.dv.as_ref().is_some_and(|dv| dv.0 == track);
        let mut streams = self.streams.iter();
        self.streams[track].is_selected
            || is_dv
                && streams.any(|stream| {
                    stream.is_selected && matches!(stream.contents, Contents::InVideo)
                })
    }

    fn add_stream(
        &mut self,
        header: header::Stream,
        picture_time: u32,
        mut entries: Vec<Entry>,
        has_flags: bool,
    ) -> Result<()> {
        let mut track = Track {
            id: self.tracks.len() as u32,
            name: header.name.clone(),
            ..Track::default()
        };
        let first = entries.iter().find(|entry| entry.size > 0).copied();
        let mut wave = None;
        let mut has_keys = true;
        let contents = match &header.kind {
            b"auds" => {
                wave = Wave::parse(&header.format);
                track.other_kind = Some(TrackKind::Audio);
                if let Some(wave) = &wave {
                    track.codec = wave.codec;
                    track.format_tag = Some(wave.tag);
                    track.audio = Some(wave.info.clone());
                    track.config = Some(wave.extra.clone());
                }
                match track.codec {
                    Codec::Mp3 | Codec::Ac3 | Codec::Dts | Codec::AacLatm => {
                        track.config = None;
                        Contents::Sound(Box::new(Framer::new(track.codec)))
                    }
                    Codec::Aac if track.config.as_ref().is_none_or(|config| config.len() < 2) => {
                        track.config = None;
                        Contents::Sound(Box::new(Framer::new(track.codec)))
                    }
                    _ => Contents::Whole,
                }
            }
            // DV cameras put pictures and sound into one stream.
            b"vids" | b"iavs" => {
                self.add_video(&header, &mut track);
                if track.codec == Codec::Xsub {
                    Contents::Xsub
                } else {
                    let lengths = Lengths::find(&mut track);
                    let mut video = Video::new(track.codec, track.config());
                    if let Some(first) = first {
                        const ENOUGH: u64 = 4 << 10;
                        let size = ENOUGH.min(first.size.into());
                        let mut data = read(&mut self.source, first.offset, size)?;
                        if let Some(lengths) = lengths {
                            data = lengths.convert(data);
                        }
                        video.look(&data);
                        let is_dv = track.codec == Codec::Dv;
                        if let Some(system) = System::find(&data, None).filter(|_| is_dv) {
                            track.video = Some(system.info(&data));
                        }
                    }
                    let aspect = video.info().and_then(|info| info.pixel_aspect);
                    if let (Some(info), Some(_)) = (&mut track.video, aspect) {
                        info.pixel_aspect = aspect;
                    }
                    // Without flags the pictures have to tell, or only the first
                    // one is sure to be a key.
                    has_keys = has_flags && entries.iter().any(|entry| entry.is_key);
                    if !has_keys && !video.knows_keys() {
                        has_keys = true;
                        if let Some(first) = entries.first_mut() {
                            first.is_key = true;
                        }
                    }
                    Contents::Video(video, lengths)
                }
            }
            b"txts" => {
                let start = match first {
                    Some(first) => read(&mut self.source, first.offset, 1024)?,
                    None => Vec::new(),
                };
                match subtitles::file(&start) {
                    Some((name, at)) => {
                        track.codec = Codec::SubtitleFile;
                        track.name = name.or(track.name);
                        // It is about the whole video.
                        entries.retain(|entry| entry.size > 0);
                        entries.truncate(1);
                        Contents::File(at)
                    }
                    None => Contents::Whole,
                }
            }
            _ => Contents::Whole,
        };
        track.config = track.config.filter(|config| !config.is_empty());
        track.windows_format = Some(header.format.clone()).filter(|format| !format.is_empty());
        let clock = clock(&header, picture_time, wave.as_ref());
        match &wave {
            Some(wave) => entries = divide_sound(entries, &clock, wave),
            None => (0..)
                .zip(&mut entries)
                .for_each(|(units, entry)| entry.units = units),
        }
        self.tracks.push(track);
        self.streams.push(Stream {
            entries,
            has_keys,
            next: 0,
            clock,
            contents,
            is_selected: true,
            waits_for_key: false,
            until: None,
            peeked: None,
        });
        Ok(())
    }

    fn add_video(&self, header: &header::Stream, track: &mut Track) {
        track.other_kind = Some(TrackKind::Video);
        // DV with sound has details of both instead.
        let bitmap = Bitmap::parse(&header.format).filter(|_| &header.kind != b"iavs");
        let Some(bitmap) = bitmap else {
            track.codec = video_codec(header.handler);
            track.fourcc = Some(header.handler);
            return;
        };
        track.fourcc = Some(bitmap.fourcc);
        track.codec = video_codec(bitmap.fourcc);
        if track.codec == Codec::Other {
            track.codec = video_codec(header.handler);
        }
        if track.codec == Codec::Xsub {
            track.other_kind = None;
        }
        // The aspect of the picture, divided by that of its size.
        let aspect = header.aspect.and_then(|(x, y)| {
            let across = x.checked_mul(bitmap.height)?;
            Some(reduced((across, y.checked_mul(bitmap.width)?)))
        });
        track.video = Some(VideoInfo {
            width: bitmap.width,
            height: bitmap.height,
            pixel_aspect: aspect.filter(|&(x, y)| x > 0 && y > 0),
        });
        track.config = Some(bitmap.extra);
    }

    /// When the last picture or sound ends.
    fn find_duration(&self) -> Option<i64> {
        let ends = self.tracks.iter().zip(&self.streams);
        let ends = ends.filter_map(|(track, stream)| {
            let last = stream.entries.last()?;
            let (units, bytes) = match (track.kind(), stream.clock.size) {
                (TrackKind::Video | TrackKind::Audio, 0) => (1, 0),
                (TrackKind::Audio, _) => (0, last.size.into()),
                _ => return None,
            };
            Some(stream.clock.time(last.units + units, bytes))
        });
        ends.max().filter(|&end| end > 0)
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn duration(&self) -> Option<i64> {
        self.duration
    }

    pub fn select(&mut self, tracks: &[usize]) {
        self.selects_all = false;
        let count = self.streams.len();
        let was_needed: Vec<bool> = (0..count).map(|track| self.is_needed(track)).collect();
        for (track, stream) in self.streams.iter_mut().enumerate() {
            stream.is_selected = tracks.contains(&track);
        }
        for (track, was_needed) in was_needed.into_iter().enumerate() {
            if self.is_needed(track) && !was_needed {
                self.start_near(track);
            }
        }
        let streams = &self.streams;
        self.packets
            .retain(|packet| streams[packet.track].is_selected);
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while self.packets.is_empty() {
            let Some(track) = self.next_track()? else {
                break;
            };
            self.read_entry(track)?;
            // The sound in DV is also read without its video.
            let streams = &self.streams;
            self.packets
                .retain(|packet| streams[packet.track].is_selected);
        }
        Ok(self.packets.pop_front())
    }

    /// Which track to read from.
    fn next_track(&mut self) -> Result<Option<usize>> {
        let mut nearest: Option<(u64, usize)> = None;
        let mut earliest: Option<(i64, usize)> = None;
        for track in 0..self.streams.len() {
            let stream = &self.streams[track];
            let Some(entry) = stream.entries.get(stream.next) else {
                continue;
            };
            if !self.is_needed(track) {
                continue;
            }
            // It may be at the end of the file, but is needed from the start.
            if matches!(stream.contents, Contents::File(_)) {
                return Ok(Some(track));
            }
            if nearest.is_none_or(|(offset, _)| entry.offset < offset) {
                nearest = Some((entry.offset, track));
            }
            if let Some(time) = self.time_of_next(track)? {
                if earliest.is_none_or(|(other, _)| time < other) {
                    earliest = Some((time, track));
                }
            }
        }
        let Some((_, nearest)) = nearest else {
            return Ok(None);
        };
        if let Some((time, earliest)) = earliest {
            let there = self.time_of_next(nearest)?;
            if there.is_some_and(|there| there > time.saturating_add(MAX_DISTANCE)) {
                return Ok(Some(earliest));
            }
        }
        Ok(Some(nearest))
    }

    /// When the next entry of a track is needed, if there is one and that is
    /// known.
    fn time_of_next(&mut self, track: usize) -> Result<Option<i64>> {
        let stream = &self.streams[track];
        let next = stream.next;
        let Some(entry) = stream.entries.get(next) else {
            return Ok(None);
        };
        match stream.contents {
            Contents::Xsub => {
                if let Some((_, time)) = stream.peeked.filter(|&(entry, _)| entry == next) {
                    return Ok(time);
                }
                let times = self.subtitle_times(track, next)?;
                let time = times.map(|(start, _)| start - SUBTITLES_BEFORE);
                self.streams[track].peeked = Some((next, time));
                Ok(time)
            }
            Contents::File(_) => Ok(None),
            _ => Ok(Some(stream.clock.time(entry.units, 0))),
        }
    }

    fn subtitle_times(&mut self, track: usize, entry: usize) -> Result<Option<(i64, i64)>> {
        let entry = self.streams[track].entries[entry];
        let size = u64::from(entry.size).min(subtitles::XSUB_TIMES as u64);
        let data = read(&mut self.source, entry.offset, size)?;
        Ok(subtitles::xsub_times(&data))
    }

    /// Reads the next entry of a track, and adds what is complete with it.
    fn read_entry(&mut self, track: usize) -> Result<()> {
        if let Some(time) = self.time_of_next(track)? {
            self.now = self.now.max(time);
        }
        let number = self.streams[track].next;
        let entry = self.streams[track].entries[number];
        // Counts even if it fails, so that reading can go on.
        self.streams[track].next += 1;
        let data = self.contents_of(track, &entry)?;
        let is_dv = self.dv.as_ref().is_some_and(|dv| dv.0 == track);
        let in_video = if is_dv { dv_sounds(&data) } else { Vec::new() };
        let stream = &mut self.streams[track];
        let mut found = Vec::new();
        let clock = stream.clock;
        let mut packet = Packet {
            track,
            time: Some(clock.time(entry.units, 0)),
            decode_time: None,
            duration: None,
            trim_start: 0,
            trim_end: 0,
            is_key: true,
            is_damaged: entry.is_cut || data.len() < entry.size as usize,
            offset: entry.offset - if entry.has_header { 8 } else { 0 },
            data,
        };
        match &mut stream.contents {
            Contents::Video(video, _) if packet.data.is_empty() => video.skip(),
            Contents::Sound(framer) if packet.data.is_empty() => {
                if entry.size > 0 {
                    framer.gap();
                }
            }
            _ if packet.data.is_empty() => {}
            Contents::Video(video, lengths) => {
                if let Some(lengths) = lengths {
                    packet.data = lengths.convert(packet.data);
                }
                packet.is_key = entry.is_key;
                packet.duration = Some(clock.duration(1));
                video.push(packet, entry.units, &clock, &mut found);
            }
            Contents::Sound(framer) => {
                // The entry tells the time, so that is what the frames refer to.
                framer.start(Mark {
                    presentation: Some(number as u64),
                    offset: packet.offset,
                    ..Mark::default()
                });
                framer.push(&packet.data);
                if packet.is_damaged {
                    framer.gap();
                }
            }
            Contents::Whole => {
                if self.tracks[track].kind() == TrackKind::Audio {
                    packet.duration = Some(match clock.size {
                        0 => clock.duration(1),
                        size => clock.duration(u64::from(entry.size / size)),
                    });
                }
                found.push(packet);
            }
            Contents::Xsub => {
                let times = subtitles::xsub_times(&packet.data);
                packet.time = times.map(|(start, _)| start);
                let duration = times.map(|(start, end)| end - start);
                packet.duration = duration.filter(|&duration| duration > 0);
                found.push(packet);
            }
            Contents::InVideo => {}
            Contents::File(start) => {
                packet.time = Some(0);
                packet.data.drain(..packet.data.len().min(*start));
                if !packet.data.is_empty() {
                    found.push(packet);
                }
            }
        }
        if stream.next == stream.entries.len() {
            match &mut stream.contents {
                Contents::Video(video, _) => video.finish(&clock, &mut found),
                Contents::Sound(framer) => framer.end(),
                _ => {}
            }
        }
        if let Contents::Sound(framer) = &mut stream.contents {
            while let Some(frame) = framer.next_frame() {
                let start = frame.presentation.and_then(|number| {
                    let entry = stream.entries.get(number as usize)?;
                    // Without a size, a chunk starts with a frame.
                    let bytes = if clock.size > 0 { frame.distance } else { 0 };
                    Some(clock.time(entry.units, bytes))
                });
                found.push(Packet {
                    track,
                    time: start.map(|start| start.saturating_add(frame.delay)),
                    decode_time: None,
                    duration: frame.duration,
                    trim_start: 0,
                    trim_end: 0,
                    is_key: frame.is_key,
                    is_damaged: frame.is_damaged,
                    offset: frame.offset,
                    data: frame.data,
                });
            }
        }
        for sound in in_video {
            if let (Some(track), Some(video)) = (self.dv_track(&sound), found.first()) {
                let packet = sound_packet(sound, track, video);
                found.push(packet);
            }
        }
        for packet in found {
            self.add_packet(packet);
        }
        Ok(())
    }

    /// Reads the contents of an entry. They are empty if the index is wrong.
    fn contents_of(&mut self, track: usize, entry: &Entry) -> Result<Vec<u8>> {
        if entry.size == 0 {
            return Ok(Vec::new());
        }
        if entry.has_header {
            let id = read(&mut self.source, entry.offset - 8, 4)?;
            let id = id.try_into().ok();
            if id.and_then(index::stream_of) != Some(track) {
                return Ok(Vec::new());
            }
        }
        read(&mut self.source, entry.offset, entry.size.into())
    }

    fn add_packet(&mut self, packet: Packet) {
        let stream = &mut self.streams[packet.track];
        if stream.waits_for_key && !packet.is_key {
            return;
        }
        stream.waits_for_key = false;
        if let Some(until) = stream.until {
            let end = packet.time.zip(packet.duration);
            if end.is_some_and(|(time, duration)| time.saturating_add(duration) <= until) {
                return;
            }
            stream.until = None;
        }
        self.packets.push_back(packet);
    }
}
