//! NUT, the container of the people who made FFmpeg and MPlayer.
//!
//! A frame has only a few bytes before it, whose meaning depends on a table in the
//! main header. Reading can start at syncpoints, which have a time and a checksum.
//! There can be an index at the end, but this library works without it.

mod codecs;
mod frames;
mod header;
mod seek;

use std::io::{Read, Seek};

use crate::lengths::Lengths;
use crate::source::Source;
use crate::{Codec, Error, Packet, Result, Track, TrackKind, language};
use frames::{Frame, Frames};
use header::{Fields, Kind, Main, Stream, Value, find};

/// How much to read for finding the tracks and when they start.
const PROBE: u64 = 8 << 20;

const UNKNOWN_VERSION: Error = Error::Unsupported("a version of NUT other than 3 and 4");

pub(crate) struct Demuxer<R> {
    frames: Frames<R>,
    tracks: Vec<Track>,
    /// For each track.
    states: Vec<State>,
    /// What counts as 0.
    start: i64,
    duration: Option<i64>,
}

struct State {
    is_selected: bool,
    /// Frames before this place in the file are left out.
    from: u64,
    waits_for_key: bool,
    /// If NAL units have their size before them.
    lengths: Option<Lengths>,
}

pub(crate) fn detect(start: &[u8]) -> bool {
    // A stream can be joined in the middle, where the headers come again.
    start.starts_with(header::ID)
        || (start.windows(8)).any(|start| start[0] == b'N' && Kind::of(start) == Some(Kind::Main))
}

/// The last frames of a stream.
#[derive(Debug, Clone, Copy, Default)]
struct End {
    /// The two latest times.
    times: [Option<i64>; 2],
    /// When the last one ends, if that is known.
    end: Option<i64>,
}

impl End {
    fn add(&mut self, time: i64, duration: Option<i64>) {
        if self.times[0].is_none_or(|last| time > last) {
            self.times = [Some(time), self.times[0]];
            self.end = duration.map(|duration| time.saturating_add(duration));
        } else if self.times[0] != Some(time) {
            self.times[1] = self.times[1].max(Some(time));
        }
    }

    /// When it ends. A frame lasts as long as the one before it.
    fn end(&self, kind: TrackKind) -> Option<i64> {
        let last = self.times[0]?;
        let is_steady = matches!(kind, TrackKind::Video | TrackKind::Audio);
        let before = self.times[1].filter(|_| is_steady).unwrap_or(last);
        let end = last.saturating_add(last.saturating_sub(before));
        Some(self.end.unwrap_or(end))
    }
}

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(mut source: Source<R>) -> Result<Demuxer<R>> {
        let limit = source.length().min(PROBE);
        let mut position = 0;
        // The first versions had other checksums, or none.
        let mut start = [0; 64];
        source.read_at(0, &mut start)?;
        let mut error = match header::old_version(&start) {
            true => UNKNOWN_VERSION,
            false => Error::Invalid("the main header is damaged"),
        };
        let main = loop {
            let found = find(&mut source, position, limit, |kind| kind == Kind::Main)?;
            let Some((offset, _, block)) = found else {
                return Err(error);
            };
            if !matches!(Main::version(&block.contents), Some(3 | 4)) {
                error = UNKNOWN_VERSION;
            } else if let Some(main) = Main::parse(&block.contents) {
                position = block.end;
                break main;
            }
            position = offset + 1;
        };
        // The headers of the streams follow, and come again later.
        let mut streams: Vec<Option<Stream>> = vec![None; main.streams];
        let mut info = Vec::new();
        let mut first = None;
        let mut end = position;
        while let Some((offset, kind, block)) = find(&mut source, position, limit, |kind| {
            !matches!(kind, Kind::Main | Kind::Index)
        })? {
            position = block.end;
            match kind {
                Kind::Stream => {
                    if let Some(stream) = Stream::parse(&block.contents, &main) {
                        let known = &mut streams[stream.number];
                        *known = known.take().or(Some(stream));
                    }
                }
                Kind::Info => info.extend(header::info(&block.contents)),
                _ => first = first.or(Some(offset)),
            }
            if first.is_none() {
                end = position;
            } else if streams.iter().all(Option::is_some) {
                break;
            }
        }
        if streams.iter().all(Option::is_none) {
            return Err(Error::Invalid("there are no tracks"));
        }
        let mut tracks: Vec<Track> = (0..)
            .zip(&streams)
            .map(|(number, stream)| match stream {
                Some(stream) => codecs::track(stream),
                None => Track {
                    id: number,
                    ..Track::default()
                },
            })
            .collect();
        for (stream, texts) in info {
            if let Some(track) = tracks.get_mut(stream) {
                describe(track, &texts);
            }
        }
        let states = tracks.iter_mut().map(|track| State {
            is_selected: true,
            from: 0,
            waits_for_key: false,
            lengths: find_lengths(track),
        });
        let states = states.collect();
        let mut demuxer = Demuxer {
            frames: Frames::new(source, main, &streams, first.unwrap_or(end)),
            tracks,
            states,
            start: 0,
            duration: None,
        };
        demuxer.find_start()?;
        demuxer.duration = demuxer.find_end()?;
        demuxer.frames.go_to(&demuxer.frames.start());
        Ok(demuxer)
    }

    /// Looks at the first frame of each track.
    fn find_start(&mut self) -> Result<()> {
        let mut starts = vec![None; self.tracks.len()];
        while let Some(frame) = self.frames.next()? {
            let after = self.frames.position();
            let start = &mut starts[frame.stream];
            if start.is_none() && frame.size > 0 {
                *start = Some(frame.time);
                // Both have the same number in the file.
                if self.tracks[frame.stream].codec == Codec::Ac3 {
                    let packet = self.read(&frame)?;
                    let version = packet.and_then(|packet| packet.data.get(5).copied());
                    if version.is_some_and(|version| version >> 3 > 10) {
                        self.tracks[frame.stream].codec = Codec::Eac3;
                    }
                }
            }
            let mut all = (0..).zip(&starts);
            let is_complete =
                all.all(|(stream, start)| start.is_some() || !self.frames.is_known(stream));
            if after - self.frames.first > PROBE || is_complete {
                break;
            }
        }
        self.start = starts.into_iter().flatten().min().unwrap_or(0);
        Ok(())
    }

    /// How long a frame lasts, for uncompressed sound.
    fn duration_of(&self, track: usize, size: u64) -> Option<i64> {
        let audio = self.tracks[track].audio.as_ref()?;
        let bytes = u64::from(audio.pcm?.bits / 8) * u64::from(audio.channels);
        let samples = size.checked_div(bytes)?;
        self.samples(track, samples)
    }

    /// How long some samples last.
    fn samples(&self, track: usize, count: u64) -> Option<i64> {
        let rate = self.tracks[track].audio.as_ref()?.sample_rate;
        let time = u128::from(count) * 1_000_000_000 + u128::from(rate) / 2;
        i64::try_from(time.checked_div(rate.into())?).ok()
    }

    /// Looks at the last frames for when they end.
    fn find_end(&mut self) -> Result<Option<i64>> {
        /// Video with large frames can need this much.
        const LARGEST: u64 = 64 << 20;
        let mut ends = vec![End::default(); self.tracks.len()];
        if self.frames.main.is_pipe {
            self.frames
                .add_places(|frame| ends[frame.stream].add(frame.time, None))?;
            return Ok(self.last_end(&ends));
        }
        let length = self.frames.source.length();
        let mut size = 256 << 10;
        loop {
            let from = length.saturating_sub(size).max(self.frames.first);
            let is_all = from == self.frames.first;
            let place = match is_all {
                true => Some(self.frames.start()),
                false => self.frames.place_from(from)?,
            };
            ends.fill(End::default());
            if let Some(place) = place {
                self.frames.go_to(&place);
                while let Some(frame) = self.frames.next()? {
                    if frame.size > 0 {
                        let duration = self.duration_of(frame.stream, frame.size);
                        ends[frame.stream].add(frame.time, duration);
                    }
                }
            }
            let mut tracks = self.tracks.iter().zip(&ends);
            let has_video = tracks.all(|(track, end)| {
                track.kind() != TrackKind::Video || end.times.iter().all(Option::is_some)
            });
            let has_any = ends.iter().any(|end| end.times[0].is_some());
            if is_all || has_video && has_any || size >= LARGEST {
                return Ok(self.last_end(&ends));
            }
            size *= 4;
        }
    }

    fn last_end(&self, ends: &[End]) -> Option<i64> {
        let ends = self.tracks.iter().zip(ends);
        let end = ends.filter_map(|(track, end)| end.end(track.kind())).max();
        end.map(|end| end.saturating_sub(self.start))
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn duration(&self) -> Option<i64> {
        self.duration
    }

    pub fn select(&mut self, tracks: &[usize]) {
        for (index, state) in self.states.iter_mut().enumerate() {
            let was_selected = state.is_selected;
            state.is_selected = tracks.contains(&index);
            if state.is_selected && !was_selected {
                (state.from, state.waits_for_key) = (0, false);
            }
        }
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while let Some(frame) = self.frames.next()? {
            let state = &mut self.states[frame.stream];
            let is_early = frame.offset < state.from || state.waits_for_key && !frame.is_key;
            if !state.is_selected || is_early {
                continue;
            }
            state.waits_for_key = false;
            if let Some(packet) = self.read(&frame)? {
                return Ok(Some(packet));
            }
        }
        Ok(None)
    }

    /// Reads the contents of the last frame. There are none if it only says that a
    /// subtitle ends.
    fn read(&mut self, frame: &Frame) -> Result<Option<Packet>> {
        let damage = self.frames.damage(frame)?;
        let track = frame.stream;
        let elided = &self.frames.main.elided[frame.elided];
        let size = damage.unwrap_or(frame.size) as usize;
        let mut data = elided.clone();
        data.resize(elided.len() + size, 0);
        let start = elided.len();
        let count = self.frames.source.read_at(frame.data, &mut data[start..])?;
        data.truncate(start + count);
        let mut trim = (0, 0);
        if frame.has_side_data {
            let mut fields = Fields::new(&data[start..]);
            let Some(samples) = side_data(&mut fields) else {
                return Ok(None);
            };
            let size = fields.at;
            data.drain(start..start + size);
            trim = samples;
        }
        if data.is_empty() {
            return Ok(None);
        }
        let duration = self.duration_of(track, data.len() as u64);
        if let Some(lengths) = &self.states[track].lengths {
            data = lengths.convert(data);
        }
        if self.tracks[track].codec == Codec::DvbSubtitle && data[0] == 0x0f {
            // FFmpeg leaves out what is around the segments.
            data = [&[0x20, 0], &data[..], &[0xff]].concat();
        }
        Ok(Some(Packet {
            track,
            time: Some(frame.time.saturating_sub(self.start)),
            decode_time: None,
            duration,
            trim_start: self.samples(track, trim.0).unwrap_or(0),
            trim_end: self.samples(track, trim.1).unwrap_or(0),
            is_key: frame.is_key,
            is_damaged: damage.is_some(),
            offset: frame.offset,
            data,
        }))
    }
}

/// Reads what is before the contents of some frames. Returns how many samples to throw
/// away at the start and at the end.
fn side_data(fields: &mut Fields) -> Option<(u64, u64)> {
    let mut trim = (0, 0);
    // The second part is about the contents, such as their title.
    for _ in 0..2 {
        for _ in 0..fields.number()? {
            if let (name, Value::Number(number)) = fields.named()? {
                match &name[..] {
                    "SkipStart" => trim.0 = number.unsigned_abs(),
                    "SkipEnd" => trim.1 = number.unsigned_abs(),
                    _ => {}
                }
            }
        }
    }
    Some(trim)
}

/// Takes what the file tells about a track.
fn describe(track: &mut Track, texts: &[(String, String)]) {
    for (name, text) in texts {
        let name = name.to_ascii_lowercase();
        match name.strip_prefix("x-").unwrap_or(&name) {
            "language" => track.language = language::find(text),
            "title" if !text.is_empty() => track.name = Some(text.clone()),
            _ => {}
        }
    }
    let language = &track.language;
    for page in &mut track.subtitle_pages {
        page.language.clone_from(language);
    }
}

/// If video is stored as in MP4, converts its configuration.
fn find_lengths(track: &mut Track) -> Option<Lengths> {
    if track.codec == Codec::H264 {
        return Lengths::find(track);
    }
    // Start codes begin with a 0.
    let config = track.config.as_ref().filter(|config| config[0] != 0)?;
    let (lengths, units) = Lengths::parse(track.codec, config)?;
    track.config = Some(units);
    Some(lengths)
}
