//! Finding places by their time. There is no index, so this looks at the times
//! in several places of the file.

use std::io::{Read, Seek};

use super::{Demuxer, PROBE, Pid, Start, is_sound_or_video, nanoseconds, split};
use crate::frames::Frame;
use crate::pes::{self, Parsed};
use crate::ts::layout::PACKET;
use crate::{Result, TrackKind};

/// Reading everything is faster over short distances.
const SHORT: u64 = 256 << 10;

/// What to look at first when going back or looking for the end.
const FIRST_STEP: u64 = 1 << 20;

impl<R: Read + Seek> Demuxer<R> {
    fn start_of(&self, track: usize) -> Option<u64> {
        let number = self.tracks[track].program;
        let mut programs = self.programs.iter();
        programs
            .find(|program| program.number == number)?
            .start_time
    }

    /// Finds out when the last picture or sound ends.
    pub(super) fn find_duration(&mut self) -> Result<Option<i64>> {
        let (first, length) = (self.layout.first, self.source.length());
        let mut size = FIRST_STEP;
        loop {
            let from = self.layout.align(length.saturating_sub(size).max(first));
            self.go_to(from);
            let mut times = vec![Vec::new(); self.tracks.len()];
            let mut end = None;
            while self.read_packet()? {
                self.collect_times(&mut times, &mut end);
            }
            self.collect_times(&mut times, &mut end);
            // Pictures do not tell how long they last, but others do.
            for times in times.iter_mut().filter(|times| times.len() > 1) {
                times.sort_unstable();
                let steps = times.windows(2).rev().take(8).map(|two| two[1] - two[0]);
                let last = times[times.len() - 1];
                end = end.max(steps.filter(|&step| step > 0).min().map(|step| last + step));
            }
            let has_enough = self.tracks.iter().zip(&times).all(|(track, times)| {
                let is_there = track.video.is_some() && !track.is_encrypted;
                times.len() > 1 || !is_there
            });
            if (has_enough && end.is_some()) || from == first || size >= PROBE {
                // If the times start again in the middle, this makes no sense.
                const MIN_BYTES_PER_SECOND: i128 = 500;
                let is_likely = |&end: &i64| {
                    let expected = i128::from(end) * MIN_BYTES_PER_SECOND / 1_000_000_000;
                    end > 0 && i128::from(length) >= expected
                };
                return Ok(end.filter(is_likely));
            }
            size *= 2;
        }
    }

    /// Takes the frames that were read. Adds the times of pictures, and moves
    /// the end after those of sound.
    fn collect_times(&mut self, times: &mut Vec<Vec<i64>>, end: &mut Option<i64>) {
        times.resize(self.tracks.len(), Vec::new());
        while let Some((track, frame)) = self.frames.pop_front() {
            let Some(time) = self.time_of(track, &frame) else {
                continue;
            };
            if is_sound_or_video(&self.tracks[track]) {
                let duration = frame.duration.unwrap_or(0);
                *end = (*end).max(Some(time.saturating_add(duration)));
            }
            if self.tracks[track].kind() == TrackKind::Video {
                times[track].push(time);
            }
        }
    }

    fn time_of(&self, track: usize, frame: &Frame) -> Option<i64> {
        let time = nanoseconds(frame.presentation?, self.start_of(track)?);
        Some(time.saturating_add(frame.delay))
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
        if let Some(offset) = found {
            self.states[lead].start = Start::At(offset);
        }
        self.go_to(found.map_or(self.layout.first, |offset| self.layout.position(offset)));
        Ok(())
    }

    /// Finds the last key packet of a track at or before a time. Returns where
    /// it is in the file.
    fn find_key(&mut self, track: usize, time: i64) -> Result<Option<u64>> {
        let first = self.layout.first;
        let mut low = first;
        let mut high = self.source.length();
        while high.saturating_sub(low) > SHORT {
            let middle = self.layout.align(low + (high - low) / 2);
            match self.time_near(track, middle, high)? {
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
            let from = self.layout.align(low.saturating_sub(distance).max(first));
            if let Some(found) = self.last_key(track, from, low, time)? {
                return Ok(Some(found));
            }
            low = from.min(low - 1);
            distance = distance.saturating_mul(2);
        }
        Ok(None)
    }

    /// The first time from a position on, of the video or sound in the same
    /// program as a track.
    fn time_near(&mut self, track: usize, mut position: u64, end: u64) -> Result<Option<i64>> {
        let Some(start) = self.start_of(track) else {
            return Ok(None);
        };
        let program = self.tracks[track].program;
        let mut packet = [0; PACKET];
        while position < end
            && self
                .layout
                .read(&mut self.source, &mut position, &mut packet)?
        {
            position += self.layout.stride as u64;
            let Some((header, contents)) = split(&packet) else {
                continue;
            };
            let Pid::Stream(index) = self.pids[usize::from(header.pid)] else {
                continue;
            };
            let other = &self.tracks[self.streams[index].parts[0].0];
            let is_useful = other.program == program && is_sound_or_video(other);
            if !header.is_start || header.is_scrambled || !is_useful {
                continue;
            }
            if let Parsed::Header(header, _) = pes::parse(contents) {
                if let Some(time) = header.decoding.or(header.presentation) {
                    return Ok(Some(nanoseconds(time, start)));
                }
            }
        }
        Ok(None)
    }

    /// Finds the last key packet at or before a time among those that start
    /// between two places.
    fn last_key(&mut self, track: usize, from: u64, end: u64, time: i64) -> Result<Option<u64>> {
        let mut found = None;
        self.go_to(from);
        loop {
            let goes_on = self.read_packet()?;
            while let Some((_, frame)) = self.frames.pop_front() {
                let is_after = self.layout.position(frame.offset) >= end;
                let start = self.start_of(track);
                let decoding = frame.decoding.zip(start);
                let decoding = decoding.map(|(time, start)| nanoseconds(time, start));
                let presentation = self.time_of(track, &frame);
                if is_after || decoding.or(presentation).is_some_and(|there| there > time) {
                    return Ok(found);
                }
                // Reading can only go on where the file tells a time.
                let is_start = frame.is_key && frame.delay == 0;
                if is_start && presentation.is_some_and(|there| there <= time) {
                    found = Some(frame.offset);
                }
            }
            if !goes_on {
                return Ok(found);
            }
        }
    }
}
