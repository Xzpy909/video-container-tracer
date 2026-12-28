//! ASF, the format of Windows Media, with the extensions `.wmv`, `.wma` and
//! `.asf`.
//!
//! The file consists of objects: a header, one with all data, and sometimes an
//! index. The data is divided into packets of the same size, as they were sent over
//! a network. These contain media objects, which are pictures or sound, or parts of
//! them.

mod header;
mod language;
mod packet;
mod seek;
mod video;

use std::collections::VecDeque;
use std::io::{Read, Seek};

use crate::frames::{Framer, Mark, reduced};
use crate::lengths::Lengths;
use crate::source::Source;
use crate::windows::{Bitmap, Wave, u16_at, video_codec};
use crate::{Codec, Error, Packet, Result, Track, TrackKind, VideoInfo};
use header::{Extension, Headers, Kind, OBJECT, Spread, u64_at};
use packet::{DataPacket, Payload};
use video::Video;

/// Tells ASF from other files.
pub(crate) fn detect(start: &[u8]) -> bool {
    start.starts_with(&header::HEADER)
}

/// How much to read at the start to find out what the times mean, and at the end
/// for the duration.
const SEARCHED: u64 = 8 << 20;

/// Larger packets only come from damage. Usually they have less than 64 KB.
const MAX_PACKET: u32 = 16 << 20;
const MIN_PACKET: u32 = 16;

/// Pictures with cover art can be in the header.
const MAX_HEADER: u64 = 256 << 20;

/// How most programs start each data packet.
const PACKET_START: [u8; 3] = [0x82, 0, 0];

const MS: i64 = 1_000_000;

pub(crate) struct Demuxer<R> {
    source: Source<R>,
    tracks: Vec<Track>,
    /// For each track.
    streams: Vec<Stream>,
    packets: VecDeque<Packet>,
    /// Where the data packets start and end.
    start: u64,
    end: u64,
    packet_size: u32,
    /// Whether all packets start with `PACKET_START`.
    has_usual_start: bool,
    /// Where the next data packet is.
    position: u64,
    /// Whether everything was taken after the last data packet.
    has_ended: bool,
    /// The time in the file that counts as 0, in milliseconds.
    base: i64,
    duration: Option<i64>,
    /// For each track.
    indexes: Vec<Option<seek::Index>>,
}

/// Where a media object starts: the place of its data packet, and which payload it
/// is.
type Place = (u64, usize);

struct Stream {
    number: u8,
    contents: Contents,
    spread: Option<Spread>,
    is_encrypted: bool,
    extensions: Vec<(Extension, Option<usize>)>,
    /// How long sound lasts, if its size tells.
    bytes_per_second: Option<u32>,
    /// Size of what can be decoded alone, for sound.
    block: usize,
    /// The media object that is not complete.
    object: Option<Object>,
    is_selected: bool,
    /// Whether to leave out what comes before a key packet.
    waits_for_key: bool,
    /// Leaves out what comes before this place.
    from: Place,
    /// Leaves out what starts before this time.
    from_time: Option<i64>,
}

enum Contents {
    Video(Box<Video>, Option<Lengths>),
    /// Frames start anywhere.
    Sound(Box<Framer>),
    /// A media object is a packet.
    Whole,
}

/// A picture, some sound or something else.
#[derive(Debug, Clone)]
struct Object {
    number: u32,
    size: usize,
    /// In nanoseconds.
    time: i64,
    duration: Option<i64>,
    pixel_aspect: Option<(u32, u32)>,
    is_key: bool,
    /// Whether a part is missing after the data.
    is_cut: bool,
    /// Where its data packet is.
    offset: u64,
    data: Vec<u8>,
}

/// A data packet with its place and contents.
struct Loaded {
    offset: u64,
    data: Vec<u8>,
    payloads: Vec<Payload>,
}

/// Reads up to a number of bytes, or less at the end of the file.
fn read<R: Read + Seek>(source: &mut Source<R>, at: u64, size: u64) -> Result<Vec<u8>> {
    let size = size.min(source.length().saturating_sub(at));
    let mut data = vec![0; size as usize];
    let count = source.read_at(at, &mut data)?;
    data.truncate(count);
    Ok(data)
}

/// Finds the object with the data. Returns where it is, and where it ends if that
/// is known.
fn find_data<R: Read + Seek>(source: &mut Source<R>, header: u64) -> Result<(u64, Option<u64>)> {
    let mut at = header;
    // There should be nothing in between.
    for _ in 0..16 {
        let object = read(source, at, OBJECT as u64)?;
        let Some(size) = u64_at(&object, 16) else {
            break;
        };
        let end = at.checked_add(size);
        if object.starts_with(&header::DATA) {
            // If the recording was interrupted, the size is still missing.
            return Ok((at, end.filter(|_| size > DATA_HEADER)));
        }
        match end {
            Some(end) if size >= OBJECT as u64 => at = end,
            _ => break,
        }
    }
    // The size of the header can be wrong.
    const NEAR: u64 = 1 << 20;
    let data = read(source, 0, NEAR)?;
    let mut windows = data.windows(header::DATA.len());
    let at = windows.position(|window| window == header::DATA);
    Ok((at.ok_or(Error::Invalid("there is no data"))? as u64, None))
}

/// The data object has its type and size, an identifier, the number of packets and
/// two other bytes before the packets.
const DATA_HEADER: u64 = 50;

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(mut source: Source<R>) -> Result<Demuxer<R>> {
        const HEADER: u64 = 30;
        let start = read(&mut source, 0, HEADER)?;
        let size = u64_at(&start, 16).ok_or(Error::Invalid("ASF header"))?;
        let (at, data_end) = find_data(&mut source, size)?;
        let header_end = at.clamp(HEADER, MAX_HEADER);
        let header = read(&mut source, HEADER, header_end - HEADER)?;
        let length = source.length();
        let start = at + DATA_HEADER;
        let end = data_end.unwrap_or(length).min(length);
        let headers = header::parse(&header, data_end.unwrap_or(length).saturating_sub(start))?;
        if headers.streams.is_empty() {
            return Err(Error::Invalid("there are no tracks"));
        }
        if !(MIN_PACKET..=MAX_PACKET).contains(&headers.packet_size) {
            return Err(Error::Invalid("size of ASF packets"));
        }
        let has_usual_start = read(&mut source, start, 3)? == PACKET_START;
        let mut demuxer = Demuxer {
            source,
            tracks: Vec::new(),
            streams: Vec::new(),
            packets: VecDeque::new(),
            start,
            end,
            packet_size: headers.packet_size,
            has_usual_start,
            position: start,
            has_ended: false,
            base: i64::try_from(headers.preroll)
                .unwrap_or(0)
                .min(u32::MAX.into()),
            duration: None,
            indexes: Vec::new(),
        };
        for stream in &headers.streams {
            demuxer.add_stream(stream);
        }
        demuxer.learn(&headers)?;
        let is_complete = data_end.is_some_and(|end| end <= length);
        demuxer.duration = match headers.duration.filter(|_| is_complete) {
            Some(duration) => i64::try_from(duration)
                .ok()
                .and_then(|ms| ms.checked_mul(MS)),
            None => demuxer.find_duration()?,
        };
        if let Some(end) = data_end {
            demuxer.find_indexes(end)?;
        }
        demuxer.indexes.resize_with(demuxer.streams.len(), || None);
        demuxer.reset();
        demuxer.position = demuxer.start;
        Ok(demuxer)
    }

    fn add_stream(&mut self, header: &header::Stream) {
        let mut track = Track {
            id: header.number.into(),
            name: header.name.clone(),
            language: header.language.clone(),
            is_encrypted: header.is_encrypted,
            ..Track::default()
        };
        if !header.format.is_empty() {
            track.windows_format = Some(header.format.clone());
        }
        let mut bytes_per_second = None;
        let mut block = 0;
        let contents = match header.kind {
            Kind::Audio => {
                track.other_kind = Some(TrackKind::Audio);
                if let Some(wave) = Wave::parse(&header.format) {
                    let has_constant_rate = !header.has_variable_rate && wave.bytes_per_second > 0;
                    bytes_per_second = has_constant_rate.then_some(wave.bytes_per_second);
                    block = wave.block as usize;
                    track.codec = wave.codec;
                    track.format_tag = Some(wave.tag);
                    track.audio = Some(wave.info);
                    track.config = Some(wave.extra);
                }
                let has_config = track
                    .config
                    .as_ref()
                    .is_some_and(|config| config.len() >= 2);
                match track.codec {
                    Codec::Aac if has_config => Contents::Whole,
                    Codec::Mp3 | Codec::Ac3 | Codec::Dts | Codec::AacLatm | Codec::Aac => {
                        track.config = None;
                        Contents::Sound(Box::new(Framer::new(track.codec)))
                    }
                    _ => Contents::Whole,
                }
            }
            Kind::Video | Kind::Jpeg => {
                track.other_kind = Some(TrackKind::Video);
                let mut size = header.size;
                if header.kind == Kind::Jpeg {
                    track.codec = Codec::Mjpeg;
                } else if let Some(bitmap) = Bitmap::parse(&header.format) {
                    track.fourcc = Some(bitmap.fourcc);
                    track.codec = video_codec(bitmap.fourcc);
                    track.config = Some(bitmap.extra);
                    size = Some((bitmap.width, bitmap.height));
                }
                track.video = size.map(|(width, height)| VideoInfo {
                    width,
                    height,
                    pixel_aspect: header.pixel_aspect.map(reduced),
                });
                let lengths = Lengths::find(&mut track);
                let video = Video::new(track.codec, track.config());
                Contents::Video(Box::new(video), lengths)
            }
            Kind::Other => Contents::Whole,
        };
        track.config = track.config.filter(|config| !config.is_empty());
        self.tracks.push(track);
        self.streams.push(Stream {
            number: header.number,
            contents,
            spread: header.spread,
            is_encrypted: header.is_encrypted,
            extensions: header.extensions.clone(),
            bytes_per_second,
            block,
            object: None,
            is_selected: true,
            waits_for_key: false,
            from: (0, 0),
            from_time: None,
        });
    }

    /// Finds out what the times mean from the start of the file.
    fn learn(&mut self, headers: &Headers) -> Result<()> {
        // With B-frames, there is usually one among this many.
        const ENOUGH: usize = 100;
        let mut counts = vec![0; self.streams.len()];
        let mut first: Option<i64> = None;
        let end = self.end.min(self.start.saturating_add(SEARCHED));
        while self.position < end {
            let is_waiting = |(stream, &count): (&Stream, &usize)| match &stream.contents {
                Contents::Video(video, _) => {
                    count < if video.is_curious() { ENOUGH } else { 1 } && !stream.is_encrypted
                }
                _ => headers.is_broadcast && count == 0 && !stream.is_encrypted,
            };
            if !self.streams.iter().zip(&counts).any(is_waiting) {
                break;
            }
            let Some(loaded) = self.load()? else {
                break;
            };
            for (track, object) in self.objects(&loaded) {
                counts[track] += 1;
                first = Some(first.map_or(object.time, |first| first.min(object.time)));
                if let Contents::Video(video, lengths) = &mut self.streams[track].contents {
                    let data = match lengths {
                        Some(lengths) => lengths.convert(object.data),
                        None => object.data,
                    };
                    if video.is_curious() {
                        video.learn(&data, object.time);
                    }
                    let aspect = video.info().and_then(|info| info.pixel_aspect);
                    if let Some(info) = &mut self.tracks[track].video {
                        let aspect = object.pixel_aspect.map(reduced).or(aspect);
                        info.pixel_aspect = info.pixel_aspect.or(aspect);
                    }
                }
            }
        }
        for stream in &mut self.streams {
            if let Contents::Video(video, _) = &mut stream.contents {
                video.decide();
            }
        }
        // What was recorded from a broadcast does not start at 0.
        if let Some(first) = first.filter(|_| headers.is_broadcast) {
            self.base += first / MS;
        }
        Ok(())
    }

    /// Finds the end of the last pictures and sound.
    fn find_duration(&mut self) -> Result<Option<i64>> {
        let size = u64::from(self.packet_size);
        let count = (self.end - self.start.min(self.end)).div_ceil(size);
        let mut last = count;
        let mut step = 1;
        let mut ends = vec![None; self.streams.len()];
        while last > 0 && (count - last) * size < SEARCHED {
            let first = last.saturating_sub(step);
            self.position = self.start + first * size;
            let end = self.start + last * size;
            while self.position < end {
                let Some(loaded) = self.load()? else {
                    break;
                };
                for payload in loaded.payloads.iter().filter(|payload| payload.start == 0) {
                    let Some(track) = self.track_of(payload) else {
                        continue;
                    };
                    let mut object = self.object(track, payload, &loaded);
                    object.size = payload.size as usize;
                    let duration = self.duration_of(track, &object).unwrap_or(0);
                    let end = object.time.saturating_add(duration);
                    ends[track] = ends[track].max(Some(end));
                }
            }
            let is_missing = |(track, end): (&Track, &Option<i64>)| {
                let is_playing = matches!(track.kind(), TrackKind::Video | TrackKind::Audio);
                is_playing && end.is_none()
            };
            if !self.tracks.iter().zip(&ends).any(is_missing) {
                break;
            }
            last = first;
            step *= 2;
        }
        Ok(ends.into_iter().flatten().max().filter(|&end| end > 0))
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn duration(&self) -> Option<i64> {
        self.duration
    }

    pub fn select(&mut self, tracks: &[usize]) {
        for track in 0..self.streams.len() {
            let is_selected = tracks.contains(&track);
            if is_selected && !self.streams[track].is_selected {
                self.reset_track(track);
            }
            self.streams[track].is_selected = is_selected;
        }
        let streams = &self.streams;
        self.packets
            .retain(|packet| streams[packet.track].is_selected);
    }

    /// Forgets everything that was read of a track.
    fn reset_track(&mut self, track: usize) {
        let stream = &mut self.streams[track];
        stream.object = None;
        stream.waits_for_key = false;
        stream.from = (0, 0);
        stream.from_time = None;
        match &mut stream.contents {
            Contents::Video(video, _) => video.reset(),
            Contents::Sound(framer) => **framer = Framer::new(self.tracks[track].codec),
            Contents::Whole => {}
        }
    }

    fn reset(&mut self) {
        for track in 0..self.streams.len() {
            self.reset_track(track);
        }
        self.packets.clear();
        self.has_ended = false;
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while self.packets.is_empty() && self.read_on()? {}
        Ok(self.packets.pop_front())
    }

    /// Reads the next data packet, and adds what is complete with it. Returns
    /// whether there was something.
    fn read_on(&mut self) -> Result<bool> {
        if self.has_ended {
            return Ok(false);
        }
        let Some(loaded) = self.load()? else {
            self.has_ended = true;
            for track in 0..self.streams.len() {
                if let Some(object) = self.streams[track].object.take() {
                    self.deliver(track, object);
                }
                self.finish(track);
            }
            return Ok(true);
        };
        for (track, object) in self.objects(&loaded) {
            self.deliver(track, object);
        }
        Ok(true)
    }

    /// Reads the data packet at the current position, or the next one after a
    /// damaged part.
    fn load(&mut self) -> Result<Option<Loaded>> {
        let size = u64::from(self.packet_size);
        let mut is_damaged = false;
        let loaded = loop {
            if self.position >= self.end {
                break None;
            }
            let offset = self.position;
            let mut data = read(&mut self.source, offset, size.min(self.end - offset))?;
            if data.is_empty() {
                // The file has become shorter.
                self.position = self.end;
                break None;
            }
            self.position = offset + size;
            let count = data.len();
            // The rest of a file that was cut off counts as contents.
            data.resize(size as usize, 0);
            if let Some(mut packet) = self.parse(&data) {
                is_damaged |= packet.is_damaged;
                for payload in &mut packet.payloads {
                    payload.data.end = payload.data.end.min(count);
                    payload.data.start = payload.data.start.min(payload.data.end);
                }
                break Some(Loaded {
                    offset,
                    data,
                    payloads: packet.payloads,
                });
            }
            is_damaged = true;
            self.position = self.find_packet(offset)?;
        };
        if is_damaged {
            for stream in &mut self.streams {
                if let Contents::Sound(framer) = &mut stream.contents {
                    framer.gap();
                }
            }
        }
        Ok(loaded)
    }

    fn parse(&self, data: &[u8]) -> Option<DataPacket> {
        let is_usual = data.starts_with(&PACKET_START);
        (is_usual || !self.has_usual_start)
            .then(|| DataPacket::parse(data))
            .flatten()
    }

    /// Finds the next data packet after a damaged one. If something was removed or
    /// added, it may be at any place.
    fn find_packet(&mut self, damaged: u64) -> Result<u64> {
        let size = self.packet_size as usize;
        let next = damaged + size as u64;
        let data = read(&mut self.source, damaged, 4 * size as u64)?;
        let is_packet = |at: usize| {
            let data = data.get(at..at + size);
            data.and_then(|data| self.parse(data))
                .is_some_and(|packet| !packet.is_damaged)
        };
        if data.len() < 2 * size || is_packet(size) {
            return Ok(next);
        }
        let mut places = (1..2 * size).filter(|&at| data[at..].starts_with(&PACKET_START));
        let found = places.find(|&at| is_packet(at) && is_packet(at + size));
        Ok(found.map_or(next, |at| damaged + at as u64))
    }

    /// The track that a payload belongs to, unless it is encrypted.
    fn track_of(&self, payload: &Payload) -> Option<usize> {
        let mut streams = self.streams.iter();
        let track = streams.position(|stream| stream.number == payload.stream)?;
        (!self.streams[track].is_encrypted).then_some(track)
    }

    fn time_of(&self, payload: &Payload) -> i64 {
        (i64::from(payload.time) - self.base) * MS
    }

    /// Puts the payloads of selected tracks together. Returns the media objects that
    /// are complete, or for which no more comes.
    fn objects(&mut self, loaded: &Loaded) -> Vec<(usize, Object)> {
        let mut found = Vec::new();
        for (number, payload) in loaded.payloads.iter().enumerate() {
            let Some(track) = self.track_of(payload) else {
                continue;
            };
            let stream = &self.streams[track];
            if !stream.is_selected || (loaded.offset, number) < stream.from {
                continue;
            }
            let is_same = |object: &Object| object.number == payload.object && payload.start > 0;
            if !stream.object.as_ref().is_some_and(is_same) {
                let next = (payload.start == 0).then(|| self.object(track, payload, loaded));
                let last = std::mem::replace(&mut self.streams[track].object, next);
                found.extend(last.map(|object| (track, object)));
            }
            let stream = &mut self.streams[track];
            // Nothing can be done with a part without the start.
            let Some(object) = &mut stream.object else {
                continue;
            };
            if object.data.len() != payload.start as usize {
                object.is_cut = true;
            }
            if !object.is_cut {
                let data = &loaded.data[payload.data.clone()];
                let missing = object.size - object.data.len();
                object.data.extend(&data[..data.len().min(missing)]);
            }
            if object.data.len() == object.size {
                found.extend(stream.object.take().map(|object| (track, object)));
            }
        }
        found
    }

    /// The media object that starts with a payload, still without contents.
    fn object(&self, track: usize, payload: &Payload, loaded: &Loaded) -> Object {
        let mut object = Object {
            number: payload.object,
            size: payload.size as usize,
            time: self.time_of(payload),
            duration: None,
            pixel_aspect: None,
            is_key: payload.is_key,
            is_cut: false,
            offset: loaded.offset,
            data: Vec::new(),
        };
        let mut rest = &loaded.data[payload.extensions.clone()];
        for &(kind, size) in &self.streams[track].extensions {
            let size = match size {
                Some(size) => size,
                None => {
                    let Some(size) = u16_at(rest, 0) else {
                        break;
                    };
                    rest = &rest[2..];
                    size.into()
                }
            };
            let Some((data, after)) = rest.split_at_checked(size) else {
                break;
            };
            match (kind, data) {
                (Extension::Duration, _) => {
                    let duration = u16_at(data, 0).filter(|&duration| duration > 0);
                    object.duration = duration.map(|duration| i64::from(duration) * MS);
                }
                (Extension::PixelAspect, &[x, y, ..]) if x > 0 && y > 0 => {
                    object.pixel_aspect = Some((x.into(), y.into()));
                }
                _ => {}
            }
            rest = after;
        }
        object
    }

    /// How long a media object lasts.
    fn duration_of(&self, track: usize, object: &Object) -> Option<i64> {
        let stream = &self.streams[track];
        // For codecs whose frames have different sizes, this is only an average.
        let is_exact = object.size.checked_rem(stream.block) == Some(0)
            && self.tracks[track].codec != Codec::Aac;
        let rate = stream.bytes_per_second.filter(|_| is_exact);
        let rate = rate.map(i64::from);
        let size = object.size as i64;
        let from_size = rate.map(|rate| (size * 1_000_000_000 + rate / 2) / rate);
        from_size.or(object.duration)
    }

    /// Makes packets of a media object.
    fn deliver(&mut self, track: usize, object: Object) {
        let duration = self.duration_of(track, &object);
        let is_video = self.tracks[track].kind() == TrackKind::Video;
        let stream = &mut self.streams[track];
        let is_damaged = object.data.len() < object.size;
        let mut data = object.data;
        if let Some(spread) = &stream.spread {
            if is_damaged {
                // Parts of it are missing everywhere.
                data.clear();
            } else {
                data = spread.restore(data);
            }
        }
        if data.is_empty() {
            return;
        }
        let packet = Packet {
            track,
            time: Some(object.time),
            decode_time: None,
            duration,
            trim_start: 0,
            trim_end: 0,
            is_key: object.is_key || !is_video,
            is_damaged,
            offset: object.offset,
            data,
        };
        let mut found = Vec::new();
        match &mut stream.contents {
            Contents::Video(video, lengths) => {
                if stream.waits_for_key && !packet.is_key {
                    return;
                }
                stream.waits_for_key = false;
                let mut packet = packet;
                if let Some(lengths) = lengths {
                    packet.data = lengths.convert(packet.data);
                }
                video.push(packet, &mut found);
            }
            Contents::Sound(framer) => {
                framer.start(Mark {
                    // It can be before 0.
                    presentation: Some(object.time as u64),
                    offset: object.offset,
                    ..Mark::default()
                });
                framer.push(&packet.data);
                if is_damaged {
                    framer.gap();
                }
                self.take_frames(track);
            }
            Contents::Whole => found.push(packet),
        }
        found.into_iter().for_each(|packet| self.add_packet(packet));
    }

    /// Nothing more comes for a track.
    fn finish(&mut self, track: usize) {
        let mut found = Vec::new();
        match &mut self.streams[track].contents {
            Contents::Video(video, _) => video.finish(&mut found),
            Contents::Sound(framer) => framer.end(),
            Contents::Whole => {}
        }
        found.into_iter().for_each(|packet| self.add_packet(packet));
        self.take_frames(track);
    }

    fn take_frames(&mut self, track: usize) {
        let stream = &mut self.streams[track];
        let rate = stream.bytes_per_second.map(u64::from);
        let mut found = Vec::new();
        if let Contents::Sound(framer) = &mut stream.contents {
            while let Some(frame) = framer.next_frame() {
                let distance = rate.map(|rate| frame.distance.saturating_mul(1_000_000_000) / rate);
                let delay = frame.delay.saturating_add(distance.unwrap_or(0) as i64);
                let start = frame.presentation.map(|start| start as i64);
                found.push(Packet {
                    track,
                    time: start.map(|start| start.saturating_add(delay)),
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
        found.into_iter().for_each(|packet| self.add_packet(packet));
    }

    fn add_packet(&mut self, packet: Packet) {
        let stream = &mut self.streams[packet.track];
        if let Some(from) = stream.from_time {
            if packet.time.is_some_and(|time| time < from) {
                return;
            }
            stream.from_time = None;
        }
        self.packets.push_back(packet);
    }
}
