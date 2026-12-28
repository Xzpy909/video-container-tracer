//! Finding places by their time. Many files have an index, but it only has some of the
//! key pictures, and is not needed: this looks at the times in several places.

use std::io::{Read, Seek};

use super::{Demuxer, Wanted};
use crate::{Result, TrackKind};

/// Reading everything is faster over short distances.
const SHORT: u64 = 256 << 10;

/// What to look at first when going back or looking for the end.
const FIRST_STEP: u64 = 256 << 10;

/// How much of the end to read at most to find out when it is.
const MAX_END: u64 = 8 << 20;

/// Where something starts that can be decoded.
#[derive(Debug, Clone, Copy)]
struct Place {
    chunk: usize,
    offset: u64,
    time: i64,
}

/// Where a track goes on after seeking.
struct Position {
    track: usize,
    /// `None` is the start of the file.
    place: Option<Place>,
    /// What to leave out after that.
    wanted: Wanted,
}

impl<R: Read + Seek> Demuxer<R> {
    /// Finds out when the last picture or sound ends.
    pub(super) fn find_duration(&mut self) -> Result<Option<i64>> {
        let mut end = None;
        for chunk in 0..self.chunks.len() {
            end = end.max(self.end_of(chunk)?);
        }
        Ok(end.filter(|&end| end > 0))
    }

    fn end_of(&mut self, chunk: usize) -> Result<Option<i64>> {
        let (start, length) = (self.chunks[chunk].start, self.chunks[chunk].end);
        let mut size = FIRST_STEP;
        loop {
            let from = length.saturating_sub(size).max(start);
            self.reset();
            self.chunks[chunk].go_to(from);
            let mut times = vec![Vec::new(); self.tracks.len()];
            let mut end = None;
            loop {
                let goes_on = self.peek(chunk)?.is_some();
                match goes_on {
                    true => self.read_packet(chunk)?,
                    false => (0..self.tracks.len()).for_each(|track| self.finish(track, false)),
                }
                times.resize(self.tracks.len(), Vec::new());
                for packet in self.packets.drain(..) {
                    let is_other = self.tracks[packet.track].kind() == TrackKind::Other;
                    if let Some(time) = packet.time.filter(|_| !is_other) {
                        let duration = packet.duration.unwrap_or(0);
                        end = end.max(Some(time.saturating_add(duration)));
                        if packet.duration.is_none() {
                            times[packet.track].push(time);
                        }
                    }
                }
                if !goes_on {
                    break;
                }
            }
            // Pictures do not tell how long they last, but others do.
            for times in times.iter_mut().filter(|times| times.len() > 1) {
                times.sort_unstable();
                let steps = times.windows(2).rev().take(8).map(|two| two[1] - two[0]);
                let step = steps.filter(|&step| step > 0).min();
                let last = times[times.len() - 1];
                end = end.max(step.map(|step| last.saturating_add(step)));
            }
            let mut all = self.tracks.iter().zip(&times);
            let has_enough = all.all(|(track, times)| {
                let is_here = self.chunks[chunk].streams.contains(&(track.id as u16));
                !is_here || track.kind() != TrackKind::Video || times.len() > 1
            });
            if has_enough && end.is_some() || from == start || size >= MAX_END {
                return Ok(end);
            }
            size *= 2;
        }
    }

    pub fn seek(&mut self, time: i64) -> Result<()> {
        let is_selected = |&track: &usize| self.states[track].is_selected;
        let selected: Vec<_> = (0..self.tracks.len()).filter(is_selected).collect();
        let of_kind = |kind| {
            let mut tracks = selected.iter().copied();
            tracks.find(|&track| self.tracks[track].kind() == kind)
        };
        let lead = of_kind(TrackKind::Video).or_else(|| of_kind(TrackKind::Audio));
        let Some(lead) = lead.or_else(|| selected.first().copied()) else {
            return Ok(());
        };

        // Each search only needs one track.
        let selects_all = std::mem::replace(&mut self.selects_all, false);
        let count = self.tracks.len();
        let found = self.find_places(&selected, lead, time);
        self.selects_all = selects_all;
        for (track, state) in self.states.iter_mut().enumerate() {
            // Tracks may have been found on the way.
            state.is_selected = selected.contains(&track) || track >= count && selects_all;
        }
        let places = found?;

        self.reset();
        for chunk in &mut self.chunks {
            chunk.go_to(chunk.end);
        }
        for position in places {
            let Position {
                track,
                place,
                wanted,
            } = position;
            let number = self.tracks[track].id as u16;
            let (first, offset) = place.map_or((0, 0), |place| (place.chunk, place.offset));
            for (index, chunk) in self.chunks.iter_mut().enumerate().skip(first) {
                // If the track goes on in another part, it is needed from its start.
                let is_first = place.is_some() && index == first;
                if is_first || chunk.streams.contains(&number) || self.tracks.len() == 1 {
                    let from = if is_first { offset } else { chunk.start };
                    let position = chunk.position().min(from);
                    chunk.go_to(position);
                }
            }
            self.states[track].from = offset;
            self.states[track].wanted = wanted;
        }
        Ok(())
    }

    /// Finds where each track goes on.
    fn find_places(&mut self, tracks: &[usize], lead: usize, time: i64) -> Result<Vec<Position>> {
        let first = self.find_key(lead, time)?;
        let mut places = Vec::new();
        for &track in tracks {
            let is_video = self.tracks[track].kind() == TrackKind::Video;
            let (place, wanted) = match first {
                Some(there) if track == lead => (first, Wanted::KeyFrom(there.time)),
                Some(there) => {
                    let wanted = match is_video {
                        true => Wanted::KeyFrom(there.time),
                        false => Wanted::EndingAfter(there.time),
                    };
                    (self.find_key(track, there.time)?, wanted)
                }
                None => (None, Wanted::KeyFrom(i64::MIN)),
            };
            places.push(Position {
                track,
                place,
                wanted,
            });
        }
        Ok(places)
    }

    /// Finds the last key packet of a track at or before a time.
    fn find_key(&mut self, track: usize, time: i64) -> Result<Option<Place>> {
        for chunk in (0..self.chunks.len()).rev() {
            let number = self.tracks[track].id as u16;
            if self.chunks.len() > 1 && !self.chunks[chunk].streams.contains(&number) {
                continue;
            }
            let start = self.chunks[chunk].start;
            let mut low = self.place_before(chunk, track, time)?;
            let mut found = self.last_key(chunk, track, (low, u64::MAX), time)?;
            // It can be further back. Look at more and more.
            let mut distance = FIRST_STEP;
            while found.is_none() && low > start {
                let from = low.saturating_sub(distance).max(start);
                found = self.last_key(chunk, track, (from, low), time)?;
                low = from;
                distance = distance.saturating_mul(2);
            }
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    /// Finds a place shortly before the packets with a time.
    fn place_before(&mut self, chunk: usize, track: usize, time: i64) -> Result<u64> {
        let (mut low, mut high) = (self.chunks[chunk].start, self.chunks[chunk].end);
        while high - low > SHORT {
            let middle = low + (high - low) / 2;
            match self.time_near(chunk, track, (middle, high))? {
                Some(there) if there <= time => low = middle,
                _ => high = middle,
            }
        }
        Ok(low)
    }

    /// The time of the first packet of a track between two places.
    fn time_near(
        &mut self,
        chunk: usize,
        track: usize,
        (from, end): (u64, u64),
    ) -> Result<Option<i64>> {
        self.chunks[chunk].go_to(from);
        while let Some(header) = self.peek(chunk)?.filter(|header| header.offset < end) {
            self.chunks[chunk].advance();
            if u32::from(header.stream) == self.tracks[track].id {
                return Ok(Some(self.time_of(&header)));
            }
        }
        Ok(None)
    }

    /// Finds the last key packet at or before a time among those that start between
    /// two places.
    fn last_key(
        &mut self,
        chunk: usize,
        track: usize,
        (from, end): (u64, u64),
        time: i64,
    ) -> Result<Option<Place>> {
        self.reset();
        for (index, state) in self.states.iter_mut().enumerate() {
            state.is_selected = index == track;
        }
        self.chunks[chunk].go_to(from);
        let mut found = None;
        loop {
            let header = self.peek(chunk)?;
            let goes_on = header.is_some_and(|header| {
                let is_later = u32::from(header.stream) == self.tracks[track].id
                    && self.time_of(&header) > time;
                // What has started is needed up to its end.
                let is_after = is_later || header.offset >= end;
                !is_after || self.states[track].contents.is_busy()
            });
            match goes_on {
                true => self.read_packet(chunk)?,
                false => self.finish(track, false),
            }
            for packet in self.packets.drain(..) {
                if let Some(there) = packet.time.filter(|&there| packet.is_key && there <= time) {
                    found = Some(Place {
                        chunk,
                        offset: packet.offset,
                        time: there,
                    });
                }
            }
            if !goes_on {
                return Ok(found);
            }
        }
    }
}
