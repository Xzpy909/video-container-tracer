//! Finding places by their time. There are indexes in some files, but they are not
//! needed for this: it looks at the times in several places.

use std::io::{Read, Seek};

use super::{Demuxer, Event, Key, PROBE, Start};
use crate::ts::is_sound_or_video;
use crate::{Result, TrackKind};

/// Reading everything is faster over short distances.
const SHORT: u64 = 256 << 10;

/// What to look at first when going back or looking for the end.
const FIRST_STEP: u64 = 1 << 20;

impl<R: Read + Seek> Demuxer<R> {
    /// Finds out when the last picture or sound ends, from the start.
    pub(super) fn find_duration(&mut self) -> Result<Option<i64>> {
        let (first, last) = (self.container.start(), self.container.end());
        let mut size = FIRST_STEP;
        loop {
            let from = last.saturating_sub(size).max(first);
            self.go_to(from);
            let mut times = Vec::new();
            let mut end = None;
            loop {
                let goes_on = self.read_event()?;
                self.collect_times(&mut times, &mut end);
                if !goes_on {
                    break;
                }
            }
            // Pictures do not tell how long they last, but others do.
            for times in times.iter_mut().filter(|times| times.len() > 1) {
                times.sort_unstable();
                let steps = times
                    .windows(2)
                    .rev()
                    .take(8)
                    .map(|two| two[1].saturating_sub(two[0]));
                let last = times[times.len() - 1];
                end = end.max(
                    steps
                        .filter(|&step| step > 0)
                        .min()
                        .map(|step| last.saturating_add(step)),
                );
            }
            let has_enough = self.tracks.iter().zip(&times).all(|(track, times)| {
                let is_there = track.video.is_some() && !track.is_encrypted;
                times.len() > 1 || !is_there
            });
            end = end.or(self.encrypted.map(|(_, last)| last));
            if (has_enough && end.is_some()) || from == first || size >= PROBE {
                let end = end.map(|end| end.saturating_sub(self.base));
                return Ok(end.filter(|&end| end > 0));
            }
            size *= 2;
        }
    }

    /// Takes the frames that were read. Adds the times of pictures, and moves the end
    /// after those of sound.
    fn collect_times(&mut self, times: &mut Vec<Vec<i64>>, end: &mut Option<i64>) {
        times.resize(self.tracks.len(), Vec::new());
        while let Some(found) = self.found.pop_front() {
            let Some(time) = found.time else {
                continue;
            };
            let track = &self.tracks[found.track];
            if is_sound_or_video(track) {
                let duration = found.frame.duration.unwrap_or(0);
                *end = (*end).max(Some(time.saturating_add(duration)));
            }
            if track.kind() == TrackKind::Video {
                times[found.track].push(time);
            }
        }
    }

    pub fn seek(&mut self, time: i64) -> Result<()> {
        let time = time.saturating_add(self.base);
        let is_useful =
            |&track: &usize| self.states[track].is_selected && !self.tracks[track].is_encrypted;
        let useful = || (0..self.tracks.len()).filter(is_useful);
        let of_kind = |kind| useful().find(|&track| self.tracks[track].kind() == kind);
        let lead = of_kind(TrackKind::Video).or_else(|| of_kind(TrackKind::Audio));
        let Some(lead) = lead.or_else(|| useful().next()) else {
            return Ok(());
        };

        // The search only needs that track.
        let states = self.states.clone();
        for (track, state) in self.states.iter_mut().enumerate() {
            state.is_selected = track == lead;
            state.start = Start::Now;
        }
        let selects_all = std::mem::replace(&mut self.selects_all, false);
        let found = self.find_key(lead, time);
        self.selects_all = selects_all;
        for (track, state) in self.states.iter_mut().enumerate() {
            // Tracks may have been found on the way.
            let before = states.get(track);
            state.is_selected = before.map_or(selects_all, |state| state.is_selected);
            state.start = Start::AtKey;
        }
        let found = found?;
        if let Some(key) = found {
            self.states[lead].start = Start::At(key);
        }
        self.go_to(found.map_or(self.container.start(), |key| key.position));
        Ok(())
    }

    /// Finds the last key packet of a track at or before a time.
    fn find_key(&mut self, track: usize, time: i64) -> Result<Option<Key>> {
        let first = self.container.start();
        let mut low = first;
        let mut high = self.container.end();
        while high.saturating_sub(low) > SHORT {
            let middle = low + (high - low) / 2;
            match self.time_near(middle, high)? {
                Some(there) if there <= time => low = middle,
                _ => high = middle,
            }
        }
        if let Some(found) = self.last_key(track, low, u64::MAX, time)? {
            return Ok(Some(found));
        }
        // It is further back. Look at more and more.
        let mut distance = FIRST_STEP;
        while low > first {
            let from = low.saturating_sub(distance).max(first);
            if let Some(found) = self.last_key(track, from, low, time)? {
                return Ok(Some(found));
            }
            low = from;
            distance = distance.saturating_mul(2);
        }
        Ok(None)
    }

    /// The first time from a position on, of any video or sound.
    fn time_near(&mut self, position: u64, end: u64) -> Result<Option<i64>> {
        self.go_to(position);
        while let Some(event) = self.container.next_event()? {
            let Event::Data(chunk) = event else {
                continue;
            };
            if chunk.position >= end {
                break;
            }
            let stream = self.current.get(&chunk.stream);
            let track = stream.map(|&index| &self.tracks[self.streams[index].track]);
            if let Some(time) = chunk.times.start {
                if track.is_some_and(is_sound_or_video) {
                    return Ok(Some(time as i64 * 100));
                }
            }
        }
        Ok(None)
    }

    /// Finds the last key packet at or before a time among those that start between
    /// two places.
    fn last_key(&mut self, track: usize, from: u64, end: u64, time: i64) -> Result<Option<Key>> {
        let is_video = self.tracks[track].kind() == TrackKind::Video;
        // Pictures that are shown earlier can come after others.
        let order = if is_video { 1_000_000_000 } else { 0 };
        let mut found = None;
        // The last key packet, and how many started in the same place.
        let mut last = (u64::MAX, 0);
        self.go_to(from);
        loop {
            let goes_on = self.read_event()?;
            while let Some(next) = self.found.pop_front() {
                let frame = &next.frame;
                let is_after = |limit: i64| next.time.is_some_and(|there| there > limit);
                if frame.offset >= end || is_after(time.saturating_add(order)) {
                    return Ok(found);
                }
                if !frame.is_key {
                    continue;
                }
                last = match last {
                    (position, count) if position == frame.offset => (position, count + 1),
                    _ => (frame.offset, 0),
                };
                // Sound can only go on where the file tells a time.
                let is_start = is_video || frame.delay == 0;
                if let Some(time) = next.time.filter(|&there| is_start && there <= time) {
                    found = Some(Key {
                        position: last.0,
                        skipped: last.1,
                        time,
                    });
                }
            }
            if !goes_on {
                return Ok(found);
            }
        }
    }
}
