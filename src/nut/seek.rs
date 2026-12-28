//! Finding places by their time, with the times in the syncpoints. No frame after one
//! of them is earlier than its time.

use std::io::{Read, Seek};

use super::Demuxer;
use super::frames::{Frame, Place};
use crate::{Result, TrackKind};

/// How much earlier than a picture the sound for its time can be in the file.
const BEFORE: i64 = 1_000_000_000;

/// Smaller parts of the file are read from start to end.
const SMALL: u64 = 64 << 10;

impl<R: Read + Seek> Demuxer<R> {
    pub fn seek(&mut self, time: i64) -> Result<()> {
        let selected = || (0..self.tracks.len()).filter(|&track| self.states[track].is_selected);
        let of_kind = |kind| selected().find(|&track| self.tracks[track].kind() == kind);
        let lead = of_kind(TrackKind::Video).or_else(|| of_kind(TrackKind::Audio));
        let Some(lead) = lead.or_else(|| selected().next()) else {
            return Ok(());
        };
        let is_alone = selected().count() == 1;
        let key = self.find_key(lead, time.saturating_add(self.start))?;
        let Some(key) = key else {
            // Nothing can be decoded, so this is as good as anything.
            self.frames.go_to(&self.frames.start());
            return Ok(());
        };
        let mut place = self.frames.place_of(&key);
        // Where each of the other tracks has something for the time of the key.
        let mut from = vec![key.offset; self.tracks.len()];
        if !is_alone {
            let (before, _) = self.places_around(key.time.saturating_sub(BEFORE))?;
            if before.offset < place.offset {
                place = before;
            }
            self.frames.go_to(&place);
            while let Some(frame) = self.frames.next()? {
                if frame.offset >= key.offset {
                    break;
                }
                let is_video = self.tracks[frame.stream].kind() == TrackKind::Video;
                if !is_video && frame.time <= key.time && frame.size > 0 {
                    from[frame.stream] = frame.offset;
                }
            }
        }
        self.frames.go_to(&place);
        for (index, state) in self.states.iter_mut().enumerate() {
            state.from = from[index];
            state.waits_for_key = self.tracks[index].kind() == TrackKind::Video;
        }
        Ok(())
    }

    /// Finds the last place where reading can start that is not after a time, or the
    /// first one. Also returns where the next one is, or the end of the file.
    fn places_around(&mut self, time: i64) -> Result<(Place, u64)> {
        let length = self.frames.source.length();
        let mut best = self.frames.start();
        let mut high = length;
        while high.saturating_sub(best.offset) > SMALL {
            let middle = best.offset + (high - best.offset) / 2;
            match self.frames.place_from(middle)? {
                Some(place) if place.offset < high && place.time <= time => best = place,
                _ => high = middle,
            }
        }
        while let Some(place) = self.frames.place_from(best.offset + 1)? {
            if place.time > time {
                return Ok((best, place.offset));
            }
            best = place;
        }
        Ok((best, length))
    }

    /// Finds the last key of a track at or before a time, or its first one.
    fn find_key(&mut self, track: usize, time: i64) -> Result<Option<Frame>> {
        let first = self.frames.first;
        let (_, mut end) = self.places_around(time)?;
        let mut size = SMALL * 4;
        loop {
            let from = end.saturating_sub(size);
            let place = match from > first {
                true => self.frames.place_from(from)?,
                false => Some(self.frames.start()),
            };
            size *= 2;
            let Some(place) = place.filter(|place| place.offset < end) else {
                if from > first {
                    continue;
                }
                break;
            };
            let mut found = None;
            self.frames.go_to(&place);
            while let Some(frame) = self.frames.next()? {
                if frame.offset >= end {
                    break;
                }
                let is_key = frame.stream == track && frame.is_key && frame.size > 0;
                if is_key && frame.time <= time {
                    found = Some(frame);
                }
            }
            if found.is_some() {
                return Ok(found);
            }
            if place.offset <= first {
                break;
            }
            end = place.offset;
        }
        self.frames.go_to(&self.frames.start());
        while let Some(frame) = self.frames.next()? {
            if frame.stream == track && frame.is_key && frame.size > 0 {
                return Ok(Some(frame));
            }
        }
        Ok(None)
    }
}
