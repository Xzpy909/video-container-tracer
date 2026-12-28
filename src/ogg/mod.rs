//! Ogg (RFC 3533), also with the older contents of OGM.
//!
//! A file consists of pages, and each of them belongs to a stream. All streams start
//! with a page that is marked, and with headers. Several files can be joined to one,
//! and everything starts again then, also the times. Such a part is called a link
//! here, as in a chain.

mod codecs;
mod comments;
mod dirac;
mod ogm;
mod pages;
mod seek;
mod stream;
mod vorbis;

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek};

use crate::source::Source;
use crate::{Error, Packet, Result, Track, TrackKind};
use codecs::{Headers, Role};
use comments::About;
pub(crate) use pages::checksum;
use pages::{Page, Pages};
use stream::{State, Stream};

/// Tells Ogg from other files.
pub(crate) fn detect(start: &[u8]) -> bool {
    start.starts_with(b"OggS\0") && start.get(5).is_some_and(|&flags| flags < 8)
}

/// How much to read at most to find the headers of all streams, and later their
/// first packets.
const PROBE: u64 = 8 << 20;

/// How far to look for whether other streams go on when one starts.
const LATE: u64 = 256 << 10;

/// Damaged files can have any number.
const MAX_TRACKS: usize = 64;
const MAX_LINKS: usize = 4096;

pub(crate) struct Demuxer<R> {
    pages: Pages<R>,
    tracks: Vec<Track>,
    /// For each track, what decoding depends on.
    keys: Vec<Vec<u8>>,
    /// For each track.
    choices: Vec<Choice>,
    links: Vec<Link>,
    is_measuring: bool,
    /// Which link is being read.
    link: usize,
    /// For each stream of that link.
    states: Vec<State>,
    packets: VecDeque<Packet>,
    selects_all: bool,
}

/// A part of the file with its own streams.
struct Link {
    start: u64,
    /// The first page that has more than headers.
    contents: u64,
    end: u64,
    streams: Vec<Stream>,
    /// The time in the link that counts as 0.
    first: i64,
    /// How much the parts before it last.
    base: i64,
    duration: Option<i64>,
    is_measured: bool,
}

#[derive(Clone, Copy)]
struct Choice {
    is_selected: bool,
    start: Start,
}

/// Which packets to leave out after going to another place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    Now,
    AtKey,
    /// At a [place](stream::place).
    At(u64),
    /// At the first packet that does not end before a time, or for video, at a
    /// key packet.
    AtTime(i64),
}

/// What was found where a stream starts.
enum Found {
    Nothing,
    /// Other streams go on, so this one is only late.
    Streams,
    Link,
}

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(source: Source<R>) -> Result<Demuxer<R>> {
        let mut demuxer = Demuxer {
            pages: Pages::new(source),
            tracks: Vec::new(),
            keys: Vec::new(),
            choices: Vec::new(),
            links: Vec::new(),
            is_measuring: false,
            link: 0,
            states: Vec::new(),
            packets: VecDeque::new(),
            selects_all: true,
        };
        demuxer.add(0)?;
        if demuxer.links.is_empty() {
            return Err(Error::Invalid("there are no streams"));
        }
        demuxer.find_links()?;
        if demuxer.tracks.is_empty() {
            return Err(Error::Invalid("there are no tracks"));
        }
        demuxer.measure_from(0)?;
        demuxer.go_to(0);
        Ok(demuxer)
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn duration(&self) -> Option<i64> {
        let last = self.links.last()?;
        let duration = last.base.saturating_add(last.duration.unwrap_or(0));
        Some(duration).filter(|&duration| duration > 0)
    }

    pub fn select(&mut self, tracks: &[usize]) {
        self.selects_all = false;
        for (index, choice) in self.choices.iter_mut().enumerate() {
            let is_selected = tracks.contains(&index);
            if is_selected && !choice.is_selected {
                choice.start = Start::Now;
            }
            choice.is_selected = is_selected;
        }
        let choices = &self.choices;
        self.packets
            .retain(|packet| choices[packet.track].is_selected);
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while self.packets.is_empty() && self.read_page()? {}
        Ok(self.packets.pop_front().map(|packet| Packet {
            offset: stream::offset(packet.offset),
            ..packet
        }))
    }

    /// Reads from a place on, which does not have to be the start of a page.
    fn go_to(&mut self, position: u64) {
        let link = self.links.partition_point(|link| link.start <= position);
        self.link = link.saturating_sub(1);
        self.packets.clear();
        self.enter(position);
    }

    /// Prepares for a place in the current link. The headers are read again if it is
    /// before the contents.
    fn enter(&mut self, position: u64) {
        let link = &mut self.links[self.link];
        let is_start = position <= link.contents;
        self.pages
            .go_to(if is_start { link.start } else { position });
        let state = |stream: &mut Stream| {
            let track = stream.track.map(|track| &self.tracks[track]);
            State::new(stream, track, is_start)
        };
        self.states = link.streams.iter_mut().map(state).collect();
    }

    /// Reads a page and adds the packets that end in it. Returns `false` at the end
    /// of the file, after which there can still be packets.
    fn read_page(&mut self) -> Result<bool> {
        let next = self.pages.next()?;
        let link = &mut self.links[self.link];
        let is_after = |page: &Page| page.offset >= link.end;
        let Some((page, data)) = next.filter(|(page, _)| !is_after(page)) else {
            self.finish_streams();
            if self.link + 1 >= self.links.len() {
                return Ok(false);
            }
            self.link += 1;
            self.enter(self.links[self.link].start);
            return Ok(true);
        };
        if page.is_first && !page.is_damaged && page.offset > link.contents {
            // Something starts that was not found before.
            let is_known = link
                .streams
                .iter()
                .any(|stream| (stream.serial, stream.offset) == (page.serial, page.offset));
            if !is_known && self.insert(&page)? {
                return Ok(true);
            }
        }
        let link = &mut self.links[self.link];
        let mut streams = link.streams.iter();
        let Some(index) = streams.position(|stream| stream.serial == page.serial) else {
            return Ok(true);
        };
        let stream = &mut link.streams[index];
        let Some(track) = stream.track else {
            return Ok(true);
        };
        if !self.choices[track].is_selected
            && (page.offset >= link.contents || !self.states[index].is_start())
        {
            self.states[index].skip(stream, &self.tracks[track]);
            return Ok(true);
        }
        let mut packets = Vec::new();
        self.states[index].push(stream, &page, &data, &mut packets);
        self.add_packets(index, packets);
        Ok(true)
    }

    /// Takes what still waits at the end of a link.
    fn finish_streams(&mut self) {
        for index in 0..self.states.len() {
            let mut packets = Vec::new();
            let stream = &mut self.links[self.link].streams[index];
            if stream
                .track
                .is_some_and(|track| self.choices[track].is_selected)
            {
                self.states[index].end(stream, &mut packets);
                self.add_packets(index, packets);
            }
        }
    }

    /// Adds packets of a stream in the current link, if they are wanted.
    fn add_packets(&mut self, stream: usize, packets: Vec<Packet>) {
        let link = &self.links[self.link];
        let Some(track) = link.streams[stream].track else {
            return;
        };
        let is_video = self.tracks[track].kind() == TrackKind::Video;
        for mut packet in packets {
            let time = |time: i64| time.saturating_sub(link.first).saturating_add(link.base);
            packet.track = track;
            packet.time = packet.time.map(time);
            packet.decode_time = packet.decode_time.map(time);
            if self.choices[track].is_wanted(is_video, &packet) {
                self.packets.push_back(packet);
            }
        }
    }

    /// Reads the headers of the streams that start at a place. If they are a new
    /// link, it goes to the end of the file at first, and the one before it ends.
    fn add(&mut self, start: u64) -> Result<Found> {
        struct New {
            place: (u32, u64),
            headers: Headers,
            partial: Vec<u8>,
            is_ready: bool,
        }
        let before = self.links.partition_point(|link| link.start < start);
        let end = self
            .links
            .get(before)
            .map_or(self.pages.length(), |next| next.start);
        let old = before.checked_sub(1).map(|before| &self.links[before]);
        let mut all: Vec<New> = Vec::new();
        let mut contents = None;
        let mut is_late = false;
        self.pages.go_to(start);
        while let Some((page, data)) = self.pages.next()? {
            if page.offset >= end || page.offset - start > PROBE {
                break;
            }
            let known = all.iter_mut().find(|new| new.place.0 == page.serial);
            let new = match known {
                Some(_) if page.is_first => break,
                Some(new) => new,
                None if page.is_first && contents.is_none() => {
                    all.push(New {
                        place: (page.serial, page.offset),
                        headers: Headers::default(),
                        partial: Vec::new(),
                        is_ready: false,
                    });
                    let last = all.len() - 1;
                    &mut all[last]
                }
                None if page.is_first => break,
                None => {
                    let mut streams = old.iter().flat_map(|link| &link.streams);
                    is_late |= streams.any(|stream| stream.serial == page.serial);
                    continue;
                }
            };
            let mut at = 0;
            for &size in &page.segments {
                let end = (at + usize::from(size)).min(data.len());
                new.partial.extend(&data[at.min(end)..end]);
                at = end;
                if size == 255 {
                    continue;
                }
                let packet = std::mem::take(&mut new.partial);
                if new.is_ready || new.headers.role(&packet) == Role::Contents {
                    new.is_ready = true;
                    if !new.headers.is_skeleton() {
                        contents = contents.or(Some(page.offset));
                    }
                } else {
                    new.headers.packets.push(packet);
                }
            }
            let has_needed =
                |new: &New| new.is_ready || new.headers.packets.len() >= new.headers.needed();
            if let Some(contents) = contents.filter(|_| all.iter().all(has_needed)) {
                // Whether the streams before it go on can take some pages.
                if old.is_none() || is_late || page.end - contents > LATE {
                    break;
                }
            }
        }
        all.retain(|new| !new.headers.packets.is_empty());
        if all.is_empty() {
            return Ok(Found::Nothing);
        }

        let mut about = HashMap::new();
        for new in all.iter().filter(|new| new.headers.is_skeleton()) {
            let packets = new.headers.packets.iter();
            let packets = packets.filter(|packet| packet.starts_with(b"fisbone\0"));
            about.extend(packets.filter_map(|packet| About::from_skeleton(packet)));
        }
        let mut used: Vec<usize> = Vec::new();
        if is_late {
            let streams = self.links[before - 1].streams.iter();
            used.extend(streams.filter_map(|stream| stream.track));
        }
        let mut streams = Vec::new();
        for new in all {
            let headers = new.headers.packets.len();
            let mut contents = new.headers.read(new.place.0);
            if new.headers.is_skeleton() {
                streams.push(Stream::new(new.place, None, headers, &contents));
                continue;
            }
            if let Some(about) = about.remove(&new.place.0) {
                about.apply(&mut contents.track);
            }
            // The same goes on in joined files.
            let is_same = |&index: &usize| {
                let track = &self.tracks[index];
                (track.codec, track.kind(), track.fourcc, track.format_tag)
                    == (
                        contents.track.codec,
                        contents.track.kind(),
                        contents.track.fourcc,
                        contents.track.format_tag,
                    )
                    && (&track.video, &track.audio)
                        == (&contents.track.video, &contents.track.audio)
                    && self.keys[index] == contents.key
                    && !used.contains(&index)
            };
            let found = (0..self.tracks.len()).find(is_same);
            let mut stream = Stream::new(new.place, found, headers, &contents);
            if found.is_none() && self.tracks.len() < MAX_TRACKS {
                stream.track = Some(self.tracks.len());
                self.tracks.push(contents.track);
                self.keys.push(contents.key);
                self.choices.push(Choice {
                    is_selected: self.selects_all || self.is_measuring,
                    start: Start::Now,
                });
            }
            used.extend(stream.track);
            streams.push(stream);
        }
        if is_late {
            self.links[before - 1].streams.extend(streams);
            return Ok(Found::Streams);
        }
        if let Some(before) = before.checked_sub(1) {
            self.links[before].end = start;
        }
        self.links.insert(
            before,
            Link {
                start,
                contents: contents.unwrap_or(end),
                end,
                streams,
                first: 0,
                base: 0,
                duration: None,
                is_measured: false,
            },
        );
        Ok(Found::Link)
    }

    /// Adds a link or stream that was only found while reading. Returns whether there
    /// was one, and reading goes on in it.
    fn insert(&mut self, page: &Page) -> Result<bool> {
        if self.links.len() >= MAX_LINKS {
            return Ok(false);
        }
        let found = self.add(page.offset)?;
        self.pages.go_to(page.end);
        match found {
            Found::Nothing => return Ok(false),
            Found::Streams => {
                // Their states start with the headers.
                let streams = &mut self.links[self.link].streams;
                for stream in &mut streams[self.states.len()..] {
                    let track = stream.track.map(|track| &self.tracks[track]);
                    self.states.push(State::new(stream, track, true));
                }
                // The one that starts here is not among them if its header has no end.
                let is_found = streams.iter().any(|stream| stream.offset == page.offset);
                if is_found {
                    self.pages.go_to(page.offset);
                }
                return Ok(is_found);
            }
            Found::Link => {}
        }
        self.finish_streams();
        let link = self.link;
        if !self.is_measuring {
            let packets = std::mem::take(&mut self.packets);
            self.links[link].is_measured = false;
            self.measure_from(link)?;
            self.packets = packets;
        }
        self.link = link + 1;
        self.enter(page.offset);
        Ok(true)
    }

    /// Measures links from one on that were not measured yet. More can be found on the
    /// way, right after the one that is measured.
    fn measure_from(&mut self, mut link: usize) -> Result<()> {
        while self.links.get(link).is_some_and(|link| !link.is_measured) {
            self.measure(link)?;
            link += 1;
        }
        // Each one starts when the one before it ends.
        let mut base = 0i64;
        for link in &mut self.links {
            link.base = base;
            base = base.saturating_add(link.duration.unwrap_or(0));
        }
        Ok(())
    }

    /// Finds out where the times of a link start, and how long it is.
    fn measure(&mut self, link: usize) -> Result<()> {
        let all = Choice {
            is_selected: true,
            start: Start::Now,
        };
        let count = self.choices.len();
        let choices = std::mem::replace(&mut self.choices, vec![all; count]);
        self.is_measuring = true;
        let result = self.read_ends(link);
        self.is_measuring = false;
        // Tracks may have been found on the way.
        let selects_all = self.selects_all;
        self.choices.truncate(count);
        for (choice, before) in self.choices.iter_mut().zip(choices) {
            *choice = before;
        }
        self.choices.resize(
            self.tracks.len(),
            Choice {
                is_selected: selects_all,
                ..all
            },
        );
        self.links[link].is_measured = true;
        self.packets.clear();
        result
    }

    fn read_ends(&mut self, index: usize) -> Result<()> {
        let (start, contents) = {
            let link = &mut self.links[index];
            (link.first, link.base) = (0, 0);
            (link.start, link.contents)
        };
        let has_first = |link: &Link| {
            let mut streams = link.streams.iter().filter(|stream| stream.is_timed());
            streams.all(|stream| stream.first.is_some())
        };
        self.go_to(start);
        while !has_first(&self.links[index])
            && self.pages.position() < contents.saturating_add(PROBE)
        {
            if !self.read_page()? || self.link != index {
                break;
            }
            self.packets.clear();
        }
        let link = &mut self.links[index];
        let firsts = link.streams.iter().filter(|stream| stream.is_timed());
        let firsts = firsts.filter_map(|stream| stream.first.map(|(_, time)| time));
        link.first = firsts.min().unwrap_or(0);

        let mut size = 2 * pages::MAX_PAGE;
        loop {
            let end = self.links[index].end;
            let from = end.saturating_sub(size).max(start);
            self.go_to(from);
            let mut ends = vec![None; MAX_TRACKS];
            loop {
                let goes_on = self.read_page()? && self.link == index;
                // Those of the next link do not come before the end of this one.
                while let Some(packet) = self.packets.pop_front() {
                    let duration = packet.duration.unwrap_or(0) - packet.trim_end;
                    let time = packet.time.map(|time| time.saturating_add(duration));
                    ends[packet.track] = time.max(ends[packet.track]);
                }
                if !goes_on {
                    break;
                }
                let link = &self.links[index];
                for (state, stream) in self.states.iter().zip(&link.streams) {
                    // The last pictures can be empty, because nothing changes.
                    let end = state.end_time(stream).filter(|_| stream.is_timed());
                    let end = end.map(|end| end.saturating_sub(link.first));
                    if let Some(track) = stream.track {
                        ends[track] = end.max(ends[track]);
                    }
                }
            }
            let link = &mut self.links[index];
            if link.end < end {
                // Another link was found.
                continue;
            }
            let timed = link.streams.iter().filter(|stream| stream.is_timed());
            let timed = timed.filter_map(|stream| stream.track);
            let found: Vec<Option<i64>> = timed.map(|track| ends[track]).collect();
            let is_done = found.iter().all(Option::is_some) || from <= start || size >= PROBE;
            if is_done {
                link.duration = found.into_iter().flatten().max().filter(|&end| end > 0);
                return Ok(());
            }
            size *= 4;
        }
    }
}

impl Choice {
    /// Whether a packet comes after the start.
    fn is_wanted(&mut self, is_video: bool, packet: &Packet) -> bool {
        let is_wanted = match self.start {
            Start::Now => true,
            Start::AtKey => packet.is_key,
            Start::At(place) => packet.offset >= place,
            Start::AtTime(start) => {
                let duration = packet.duration.filter(|_| !is_video);
                packet.is_key
                    && packet.time.is_none_or(|time| match duration {
                        Some(duration) => time.saturating_add(duration) > start,
                        None => time >= start,
                    })
            }
        };
        let is_wanted = is_wanted && self.is_selected;
        if is_wanted {
            self.start = Start::Now;
        }
        is_wanted
    }
}
