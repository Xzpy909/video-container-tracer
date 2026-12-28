//! Finding places by their time. Some files have an index, but it can be wrong,
//! and is not needed: this looks at the times in several places of the file.

use std::io::{Read, Seek};

use super::body::SCRIPT;
use super::{Demuxer, PROBE, Start};
use crate::{Result, TrackKind};

/// Reading everything is faster over short distances.
const SHORT: u64 = 256 << 10;

/// What to look at first when going back or looking for the end.
const FIRST_STEP: u64 = 1 << 20;

/// How much later than the pictures the sound for them can be in the file, in
/// nanoseconds, or the other way around.
const MAX_DISTANCE: i64 = 1_000_000_000;

impl<R: Read + Seek> Demuxer<R> {
    /// Finds out when the last picture or sound ends.
    pub(super) fn find_duration(&mut self) -> Result<Option<i64>> {
        let length = self.tags.length();
        let mut size = FIRST_STEP;
        loop {
            let from = length.saturating_sub(size);
            self.go_to(from);
            let mut times = vec![Vec::new(); self.tracks.len()];
            let mut end = None;
            loop {
                let goes_on = self.read_tag()?;
                times.resize(self.tracks.len(), Vec::new());
                while let Some(packet) = self.packets.pop_front() {
                    let kind = self.tracks[packet.track].kind();
                    let Some(time) = packet.time.filter(|_| kind != TrackKind::Subtitle) else {
                        continue;
                    };
                    end = end.max(Some(time.saturating_add(packet.duration.unwrap_or(0))));
                    if kind == TrackKind::Video {
                        times[packet.track].push(time);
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
                track.kind() != TrackKind::Video || track.is_encrypted || times.len() > 1
            });
            if has_enough && end.is_some() || from == 0 || size >= PROBE {
                return Ok(end.filter(|&end| end > 0));
            }
            size *= 2;
        }
    }

    pub fn seek(&mut self, time: i64) -> Result<()> {
        let is_selected = |&track: &usize| self.states[track].is_selected;
        let selected = || (0..self.tracks.len()).filter(is_selected);
        let of_kind = |kind| selected().find(|&track| self.tracks[track].kind() == kind);
        let lead = of_kind(TrackKind::Video).or_else(|| of_kind(TrackKind::Audio));
        let Some(lead) = lead.or_else(|| selected().next()) else {
            return Ok(());
        };

        // The search only needs that track.
        let before: Vec<_> = self.states.iter().map(|state| state.is_selected).collect();
        for (track, state) in self.states.iter_mut().enumerate() {
            state.is_selected = track == lead;
            state.start = Start::Now;
        }
        let selects_all = std::mem::replace(&mut self.selects_all, false);
        let found = self.find_place(lead, time);
        self.selects_all = selects_all;
        for (track, state) in self.states.iter_mut().enumerate() {
            // Tracks may have been found on the way.
            state.is_selected = before.get(track).copied().unwrap_or(selects_all);
        }
        let (from, start, there) = match found? {
            Some((from, offset, there)) => (from, Start::At(offset), Some(there)),
            None => (0, Start::AtKey, None),
        };
        self.go_to(from);
        for (track, state) in self.states.iter_mut().enumerate() {
            state.start = match there {
                _ if track == lead => start,
                Some(there) => Start::AtTime(there),
                None => Start::AtKey,
            };
        }
        Ok(())
    }

    /// Finds the last key packet of a track at or before a time. Returns where to
    /// read from, where it is, and its time.
    fn find_place(&mut self, track: usize, time: i64) -> Result<Option<(u64, u64, i64)>> {
        let Some((offset, there)) = self.find_key(track, time)? else {
            return Ok(None);
        };
        // What the other tracks have for the same time can come before it.
        let from = self.place_before(there.saturating_sub(MAX_DISTANCE))?;
        Ok(Some((from.min(offset), offset, there)))
    }

    fn find_key(&mut self, track: usize, time: i64) -> Result<Option<(u64, i64)>> {
        let mut low = self.place_before(time)?;
        if let Some(found) = self.last_key(track, low, u64::MAX, time)? {
            return Ok(Some(found));
        }
        // It is further back. Look at more and more.
        let mut distance = FIRST_STEP;
        while low > 0 {
            let from = low.saturating_sub(distance);
            if let Some(found) = self.last_key(track, from, low, time)? {
                return Ok(Some(found));
            }
            low = from;
            distance = distance.saturating_mul(2);
        }
        Ok(None)
    }

    /// Finds a place shortly before the tags with a time.
    fn place_before(&mut self, time: i64) -> Result<u64> {
        let mut low = 0;
        let mut high = self.tags.length();
        while high - low > SHORT {
            let middle = low + (high - low) / 2;
            match self.time_near(middle, high)? {
                Some(there) if there <= time => low = middle,
                _ => high = middle,
            }
        }
        Ok(low)
    }

    /// The time of the first tag with sound or video between two places.
    fn time_near(&mut self, position: u64, end: u64) -> Result<Option<i64>> {
        self.tags.go_to(position);
        while let Some(tag) = self.tags.next()? {
            if tag.offset >= end {
                break;
            }
            // Those with other things often have no time.
            if tag.kind != SCRIPT && tag.size > 0 {
                return Ok(Some(tag.time - self.start));
            }
        }
        Ok(None)
    }

    /// Finds the last key packet at or before a time among those that start
    /// between two places. Returns where it is and its time.
    fn last_key(
        &mut self,
        track: usize,
        from: u64,
        end: u64,
        time: i64,
    ) -> Result<Option<(u64, i64)>> {
        let mut found: Option<(u64, i64)> = None;
        self.go_to(from);
        loop {
            let goes_on = self.read_tag()?;
            while let Some(packet) = self.packets.pop_front() {
                let decoding = packet.decode_time.or(packet.time);
                if packet.track != track
                    || packet.offset >= end
                    || decoding.is_some_and(|there| there > time)
                {
                    return Ok(found);
                }
                // A tag with sound can have several frames. Reading goes on at the
                // first one.
                let is_start = packet.is_key && found.is_none_or(|(at, _)| at < packet.offset);
                if let Some(there) = packet.time.filter(|&there| is_start && there <= time) {
                    found = Some((packet.offset, there));
                }
            }
            if !goes_on {
                return Ok(found);
            }
        }
    }
}
