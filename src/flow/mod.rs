//! USM, NSV and VIVO, which have video and sound in turn in small parts.
//!
//! They have little in common in their details, but none of them has an index that is
//! good enough, and times mostly come from counting. So each part can only be read when
//! it is known how much came before it. This remembers what was known at key pictures,
//! to go back there. To go forward, it reads the file up to that place once.

mod nsv;
mod usm;

mod vivo;

use std::collections::VecDeque;
use std::io::{Read, Seek};

use crate::avi::{self, video::Video};
use crate::frames::{Framer, Mark};
use crate::source::Source;
use crate::{Error, Format, Packet, Result, Track, TrackKind};

pub(crate) use nsv::{Nsv, State as NsvState};

pub(crate) use usm::{State as UsmState, Usm};
pub(crate) use vivo::{State as VivoState, Vivo};

/// Damaged files must not have any number of tracks.
const MAX_TRACKS: usize = 64;

/// How far apart the places are that this remembers for sound, in nanoseconds.
const STEP: i64 = 500_000_000;

/// Times of a `Framer` cannot be negative.
const BIAS: i64 = 1 << 62;

/// Tells these formats from others.
pub(crate) fn detect(start: &[u8]) -> Option<Format> {
    if usm::detect(start) {
        return Some(Format::Usm);
    }
    if vivo::detect(start) {
        return Some(Format::Vivo);
    }
    None
}

/// NSV can start in the middle of a stream, so other formats are more certain.
pub(crate) fn detect_later(start: &[u8]) -> Option<Format> {
    nsv::detect(start).then_some(Format::Nsv)
}

/// What divides a file into parts.
pub(crate) trait Parts {
    /// What is known at a place in the file.
    type State: Clone;

    /// The state at the start.
    fn start(&self) -> Self::State;

    /// Where the next part starts, or something before it.
    fn position(state: &Self::State) -> u64;

    fn tracks(&self) -> &[Track];

    fn tracks_mut(&mut self) -> &mut Vec<Track>;

    /// How the contents of a track are divided.
    fn contents(&self, track: usize) -> Contents;

    /// Reads the next part, and adds what is in it to `units`. Returns `false` at the end.
    fn next(&mut self, state: &mut Self::State, units: &mut Vec<Unit>) -> Result<bool>;

    /// How long the file says that it is, if that can be right.
    fn duration(&self) -> Option<i64>;
}

/// A picture, some sound or a subtitle in a part of the file.
#[derive(Default)]
pub(crate) struct Unit {
    pub track: usize,
    pub time: Option<i64>,
    pub duration: Option<i64>,
    /// For video whose pictures may be in another order.
    pub place: Option<Place>,
    pub is_key: bool,
    /// Whether something is missing before it.
    pub is_after_gap: bool,
    pub is_damaged: bool,
    pub offset: u64,
    pub data: Vec<u8>,
}

/// The place of a picture in the order of decoding, and how to get its time.
#[derive(Clone, Copy)]
pub(crate) struct Place {
    pub number: u64,
    pub clock: avi::Clock,
    /// What to add to the time.
    pub base: i64,
}

/// What to do with units.
pub(crate) enum Contents {
    /// Each is a packet.
    Whole,
    /// Each is a picture. The last clock is there for those that wait.
    Pictures(Box<Video>, Option<Place>),
    /// Frames start anywhere.
    Stream(Box<Framer>),
}

/// Reading from some place on.
struct Flow<S> {
    state: S,
    contents: Vec<Contents>,
    packets: VecDeque<Packet>,
    units: Vec<Unit>,
    is_at_end: bool,
}

impl<S> Flow<S> {
    fn new(state: S) -> Flow<S> {
        Flow {
            state,
            contents: Vec::new(),
            packets: VecDeque::new(),
            units: Vec::new(),
            is_at_end: false,
        }
    }

    /// Reads a part of the file. What is complete with it is added to `packets`.
    fn read<P: Parts<State = S>>(
        &mut self,
        parts: &mut P,
        is_wanted: impl Fn(usize) -> bool,
    ) -> Result<()> {
        self.units.clear();
        self.is_at_end = !parts.next(&mut self.state, &mut self.units)?;
        while self.contents.len() < parts.tracks().len() {
            self.contents.push(parts.contents(self.contents.len()));
        }
        for unit in std::mem::take(&mut self.units) {
            if is_wanted(unit.track) {
                self.add(unit);
            }
        }
        if self.is_at_end {
            for track in 0..self.contents.len() {
                self.finish(track);
            }
        }
        Ok(())
    }

    fn add(&mut self, unit: Unit) {
        let track = unit.track;
        let packet = Packet {
            track,
            time: unit.time,
            decode_time: None,
            duration: unit.duration,
            trim_start: 0,
            trim_end: 0,
            is_key: unit.is_key,
            is_damaged: unit.is_damaged,
            offset: unit.offset,
            data: unit.data,
        };
        match &mut self.contents[track] {
            Contents::Pictures(video, last) if unit.place.is_some() => {
                let Some(place) = unit.place else {
                    return;
                };
                let is_new = last.is_some_and(|last| last.base != place.base);
                if is_new {
                    self.finish(track);
                    return self.add_picture(packet, place);
                }
                let mut packets = Vec::new();
                video.push(packet, place.number, &place.clock, &mut packets);
                *last = Some(place);
                self.take(packets, place.base);
            }
            Contents::Stream(framer) => {
                if unit.is_after_gap {
                    framer.gap();
                }
                framer.start(Mark {
                    presentation: unit.time.map(|time| time.saturating_add(BIAS) as u64),
                    offset: unit.offset,
                    ..Mark::default()
                });
                framer.push(&packet.data);
                if unit.is_damaged {
                    framer.gap();
                }
                self.take_frames(track);
            }
            Contents::Whole | Contents::Pictures(..) => {
                if !packet.data.is_empty() {
                    self.packets.push_back(packet);
                }
            }
        }
    }

    fn add_picture(&mut self, packet: Packet, place: Place) {
        let mut packets = Vec::new();
        if let Contents::Pictures(video, last) = &mut self.contents[packet.track] {
            video.push(packet, place.number, &place.clock, &mut packets);
            *last = Some(place);
        }
        self.take(packets, place.base);
    }

    fn take(&mut self, packets: Vec<Packet>, base: i64) {
        for mut packet in packets {
            for time in [&mut packet.time, &mut packet.decode_time] {
                *time = time.map(|time| time.saturating_add(base));
            }
            if !packet.data.is_empty() {
                self.packets.push_back(packet);
            }
        }
    }

    fn take_frames(&mut self, track: usize) {
        let Contents::Stream(framer) = &mut self.contents[track] else {
            return;
        };
        while let Some(frame) = framer.next_frame() {
            let time = frame.presentation.map(|time| {
                let time = (time as i64).saturating_sub(BIAS);
                time.saturating_add(frame.delay)
            });
            self.packets.push_back(Packet {
                track,
                time,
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

    /// Takes what waits for something that does not come.
    fn finish(&mut self, track: usize) {
        match &mut self.contents[track] {
            Contents::Whole => {}
            Contents::Pictures(video, last) => {
                let Some(place) = *last else {
                    return;
                };
                let mut packets = Vec::new();
                video.finish(&place.clock, &mut packets);
                self.take(packets, place.base);
            }
            Contents::Stream(framer) => {
                framer.end();
                self.take_frames(track);
            }
        }
    }
}

/// A place where decoding can start.
struct Point<S> {
    track: usize,
    time: i64,
    offset: u64,
    state: S,
}

/// Reads ahead, to find out where key pictures are.
struct Scout<S> {
    flow: Flow<S>,
    /// The state before each of the last parts.
    recent: VecDeque<S>,
    points: Vec<Point<S>>,
    /// For each track, up to which time everything was seen, and how long the last packet
    /// was.
    seen: Vec<(i64, i64)>,
    /// When the last picture or sound ends.
    end: i64,
}

impl<S: Clone> Scout<S> {
    fn new(state: S) -> Scout<S> {
        Scout {
            flow: Flow::new(state),
            recent: VecDeque::new(),
            points: Vec::new(),
            seen: Vec::new(),
            end: 0,
        }
    }

    fn read<P: Parts<State = S>>(&mut self, parts: &mut P) -> Result<()> {
        /// Pictures do not wait for longer.
        const RECENT: usize = 256;
        if self.recent.len() >= RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(self.flow.state.clone());
        self.flow.read(parts, |_| true)?;
        self.seen.resize(parts.tracks().len(), (i64::MIN, 0));
        while let Some(packet) = self.flow.packets.pop_front() {
            let Packet {
                track,
                time: Some(time),
                offset,
                ..
            } = packet
            else {
                // Without its own time, a picture can still tell how far this is.
                if let Some(time) = packet.decode_time {
                    let seen = &mut self.seen[packet.track];
                    *seen = (seen.0.max(time), seen.1);
                }
                continue;
            };
            let kind = parts.tracks()[track].kind();
            let is_video = kind == TrackKind::Video;
            let (last, length) = self.seen[track];
            let step = time.saturating_sub(last).max(0);
            let length = packet.duration.unwrap_or(match last {
                i64::MIN => length,
                _ if is_video && step > 0 => step.min(STEP),
                _ => length,
            });
            self.seen[track] = (last.max(time), length);
            if kind != TrackKind::Subtitle {
                self.end = self.end.max(time.saturating_add(length));
            }
            let mut points = self.points.iter().rev().take(MAX_TRACKS);
            let known = points.find(|point| point.track == track);
            let is_far = known.is_none_or(|known| time.saturating_sub(known.time) >= STEP);
            if !packet.is_key || kind == TrackKind::Audio && !is_far {
                continue;
            }
            let mut recent = self.recent.iter().rev();
            let Some(state) = recent.find(|state| P::position(state) <= offset) else {
                continue;
            };
            self.points.push(Point {
                track,
                time,
                offset,
                state: state.clone(),
            });
        }
        Ok(())
    }

    /// Whether everything of a track up to a time was seen.
    fn has_passed(&self, track: usize, time: i64) -> bool {
        self.flow.is_at_end || self.seen.get(track).is_some_and(|seen| seen.0 > time)
    }
}

#[derive(Clone, Copy)]
struct Selection {
    is_selected: bool,
    /// Leaves out what comes before a key packet.
    waits_for_key: bool,
}

/// `S` is the state of `P`.
pub(crate) struct Demuxer<P, S> {
    parts: P,
    flow: Flow<S>,
    scout: Scout<S>,
    /// For each track.
    selections: Vec<Selection>,
    selects_all: bool,
    /// Leaves out what comes before this place.
    from: u64,
    /// Leaves out the packets of a track that end before a time.
    until: Option<(usize, i64)>,
    duration: Option<i64>,
}

impl<P: Parts<State = S>, S: Clone> Demuxer<P, S> {
    pub fn open(parts: P) -> Result<Demuxer<P, S>> {
        /// How much to read for finding out about the tracks.
        const PROBE: usize = 512;
        let start = parts.start();
        let mut demuxer = Demuxer {
            flow: Flow::new(start.clone()),
            scout: Scout::new(start.clone()),
            parts,
            selections: Vec::new(),
            selects_all: true,
            from: 0,
            until: None,
            duration: None,
        };
        let is_known = |demuxer: &Demuxer<P, S>| {
            let contents = &demuxer.scout.flow.contents;
            let is_known = |(track, contents): (&Track, &Contents)| match contents {
                Contents::Stream(framer) => track.audio.is_some() || framer.audio().is_some(),
                Contents::Pictures(video, _) => track.video.is_some() || video.info().is_some(),
                Contents::Whole => true,
            };
            let tracks = demuxer.parts.tracks();
            !tracks.is_empty() && tracks.iter().zip(contents).all(is_known)
        };
        for _ in 0..PROBE {
            demuxer.scout.read(&mut demuxer.parts)?;
            if demuxer.scout.flow.is_at_end || is_known(&demuxer) {
                break;
            }
        }
        let contents = &demuxer.scout.flow.contents;
        let tracks = demuxer.parts.tracks_mut();
        for (track, contents) in tracks.iter_mut().zip(contents) {
            match contents {
                Contents::Stream(framer) => {
                    track.audio = framer.audio().cloned().or(track.audio.take());
                }
                Contents::Pictures(video, _) => {
                    track.video = video.info().cloned().or(track.video.take());
                }
                Contents::Whole => {}
            }
        }
        demuxer.duration = demuxer.parts.duration();
        if demuxer.duration.is_none() {
            while !demuxer.scout.flow.is_at_end {
                demuxer.scout.read(&mut demuxer.parts)?;
            }
            demuxer.duration = Some(demuxer.scout.end).filter(|&end| end > 0);
        }
        if demuxer.parts.tracks().is_empty() {
            return Err(Error::Invalid("there are no tracks"));
        }
        demuxer.add_selections();
        Ok(demuxer)
    }

    pub fn tracks(&self) -> &[Track] {
        self.parts.tracks()
    }

    pub fn duration(&self) -> Option<i64> {
        self.duration
    }

    fn add_selections(&mut self) {
        let selection = Selection {
            is_selected: self.selects_all,
            waits_for_key: false,
        };
        self.selections.resize(self.parts.tracks().len(), selection);
    }

    pub fn select(&mut self, tracks: &[usize]) {
        self.selects_all = false;
        for (index, selection) in self.selections.iter_mut().enumerate() {
            let was_selected = selection.is_selected;
            selection.is_selected = tracks.contains(&index);
            if selection.is_selected && !was_selected {
                selection.waits_for_key = false;
                // What it knew is from before.
                if let Some(contents) = self.flow.contents.get_mut(index) {
                    *contents = self.parts.contents(index);
                }
            }
        }
        let selections = &self.selections;
        self.flow
            .packets
            .retain(|packet| selections[packet.track].is_selected);
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            while let Some(packet) = self.flow.packets.pop_front() {
                if self.is_wanted(&packet) {
                    return Ok(Some(packet));
                }
            }
            if self.flow.is_at_end {
                return Ok(None);
            }
            let (selections, selects_all) = (&self.selections, self.selects_all);
            self.flow.read(&mut self.parts, |track| {
                let selection = selections.get(track);
                selection.map_or(selects_all, |selection| selection.is_selected)
            })?;
            self.add_selections();
        }
    }

    /// Whether a packet comes after the place that this went to.
    fn is_wanted(&mut self, packet: &Packet) -> bool {
        if packet.offset < self.from {
            return false;
        }
        if let Some((track, time)) = self.until {
            if track == packet.track {
                let end = packet.time.zip(packet.duration);
                if end.is_some_and(|(start, length)| start.saturating_add(length) <= time) {
                    return false;
                }
                self.until = None;
            }
        }
        let selection = &mut self.selections[packet.track];
        if selection.waits_for_key && !packet.is_key {
            return false;
        }
        selection.waits_for_key = false;
        true
    }

    pub fn seek(&mut self, time: i64) -> Result<()> {
        let tracks = self.parts.tracks().iter().zip(&self.selections);
        // Encrypted ones have no packets.
        let mut selected = (0..).zip(tracks).filter_map(|(index, (track, selection))| {
            let has_packets = selection.is_selected && !track.is_encrypted;
            has_packets.then(|| (index, track.kind()))
        });
        let of_kind = |wanted| {
            let mut tracks = selected.clone().filter(|&(_, kind)| kind == wanted);
            tracks.next()
        };
        let lead = of_kind(TrackKind::Video).or_else(|| of_kind(TrackKind::Audio));
        let Some((lead, _)) = lead.or_else(|| selected.next()) else {
            return Ok(());
        };
        let is_video = self.parts.tracks()[lead].kind() == TrackKind::Video;
        while !self.scout.has_passed(lead, time) {
            self.scout.read(&mut self.parts)?;
        }
        self.add_selections();
        let points = self.scout.points.iter().filter(|point| point.track == lead);
        let best = points
            .clone()
            .filter(|point| point.time <= time)
            .max_by_key(|point| point.time);
        let first = || points.clone().next();
        let best = best.or_else(first);
        self.from = best.map_or(0, |point| point.offset);
        self.until = (!is_video).then_some((lead, time));
        let state = best.map_or_else(|| self.parts.start(), |point| point.state.clone());
        self.flow = Flow::new(state);
        let tracks = self.parts.tracks().iter();
        for (selection, track) in self.selections.iter_mut().zip(tracks) {
            selection.waits_for_key = track.kind() == TrackKind::Video;
        }
        Ok(())
    }
}

/// Reads as much as there is of some bytes.
fn read<R: Read + Seek>(source: &mut Source<R>, position: u64, size: usize) -> Result<Vec<u8>> {
    let rest = source.length().saturating_sub(position);
    let mut data = vec![0; size.min(usize::try_from(rest).unwrap_or(usize::MAX))];
    let count = source.read_at(position, &mut data)?;
    data.truncate(count);
    Ok(data)
}

/// So many times `scale / rate` seconds, in nanoseconds.
fn scaled(units: i64, scale: u64, rate: u64) -> i64 {
    let rate = i128::from(rate.max(1));
    let time = i128::from(units).saturating_mul(i128::from(scale) * 1_000_000_000);
    let time = time.saturating_add(rate / 2).div_euclid(rate);
    // Room for adding something to it.
    time.clamp(-(1 << 60), 1 << 60) as i64
}
