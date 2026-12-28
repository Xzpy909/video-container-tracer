//! Finding places by their time.

use std::io::{Read, Seek};

use super::video::Picture;
use super::{Contents, Demuxer, HEAD, NANOSECONDS, Place, klv, scale};
use crate::{Result, TrackKind};

/// How many B-frames after a picture to look at.
const MAX_BIDIRECTIONAL: i64 = 32;

impl<R: Read + Seek> Demuxer<R> {
    pub fn seek(&mut self, time: i64) -> Result<()> {
        let is_readable = |&track: &usize| {
            let state = &self.states[track];
            state.is_selected && !matches!(state.contents, Contents::Encrypted)
        };
        let selected = || (0..self.tracks.len()).filter(is_readable);
        let of_kind = |kind| selected().find(|&track| self.tracks[track].kind() == kind);
        let lead = of_kind(TrackKind::Video).or_else(|| of_kind(TrackKind::Audio));
        let Some(lead) = lead.or_else(|| selected().next()) else {
            return Ok(());
        };
        let last = self.count(lead)?.saturating_sub(1);
        let wanted = self.states[lead].unit_at(time).min(last);
        let unit = match self.states[lead].contents {
            Contents::Video(_) => self.find_key(lead, wanted, last)?,
            _ => self.find_part(lead, wanted)?,
        };
        let share = u64::from(self.states[lead].share);
        let there = self.states[lead].time(unit as i64);

        self.packets.clear();
        for track in 0..self.states.len() {
            let codec = self.tracks[track].codec;
            self.states[track].reset(codec);
            let is_video = matches!(self.states[track].contents, Contents::Video(_));
            self.states[track].waits_for_key = is_video;
        }
        for number in 0..self.containers.len() {
            let is_mine = matches!(self.states[lead].place, Place::Mixed(other) if other == number);
            let container = &self.containers[number];
            let unit = match is_mine {
                true => unit / share,
                false => {
                    let mut states = self.states.iter();
                    let start = states
                        .find(|state| matches!(state.place, Place::Mixed(other) if other == number))
                        .map_or(0, |state| state.start);
                    let time = there.saturating_add(start).max(0);
                    scale(time, NANOSECONDS, container.rate).max(0) as u64
                }
            };
            let container = &mut self.containers[number];
            let found = container.frames.find(&mut self.source, unit)?;
            container.is_done = found.is_none();
            if let Some(cursor) = found {
                container.frames.cursor = cursor;
            }
        }
        for track in 0..self.states.len() {
            self.go_to_time(track, there);
        }
        if let Place::Clip(clip) = &mut self.states[lead].place {
            clip.next = unit;
        }
        Ok(())
    }

    /// Goes to a time in a track that has its contents together.
    pub(super) fn go_to_time(&mut self, track: usize, time: i64) {
        let unit = self.states[track].unit_at(time);
        let state = &mut self.states[track];
        let is_file = matches!(state.contents, Contents::File);
        if let Place::Clip(clip) = &mut state.place {
            clip.next = if is_file { 0 } else { unit };
        }
    }

    /// How many parts a track has.
    fn count(&mut self, track: usize) -> Result<u64> {
        let share = u64::from(self.states[track].share);
        match &self.states[track].place {
            Place::Clip(clip) => Ok(clip.count()),
            &Place::Mixed(container) => {
                let frames = &mut self.containers[container].frames;
                Ok(frames.count(&mut self.source)? * share)
            }
        }
    }

    /// Finds the last key picture that is shown at or before a unit, or else the
    /// first one.
    fn find_key(&mut self, track: usize, wanted: u64, last: u64) -> Result<u64> {
        let mut unit = wanted;
        loop {
            let picture = self.look(track, unit)?;
            if picture.is_some_and(|picture| picture.is_key)
                && self.shown(track, unit)? <= wanted as i64
            {
                return Ok(unit);
            }
            if unit == 0 {
                break;
            }
            unit -= 1;
        }
        for unit in 0..=last {
            if self
                .look(track, unit)?
                .is_some_and(|picture| picture.is_key)
            {
                return Ok(unit);
            }
        }
        Ok(0)
    }

    /// When a picture is shown, in edit units.
    fn shown(&mut self, track: usize, unit: u64) -> Result<i64> {
        let unit = unit as i64;
        let mut count = 0;
        while count < MAX_BIDIRECTIONAL {
            let Contents::Video(video) = &self.states[track].contents else {
                break;
            };
            if !video.waits() {
                break;
            }
            let next = self.look(track, (unit + count + 1) as u64)?;
            let Contents::Video(video) = &self.states[track].contents else {
                break;
            };
            if !next.is_some_and(|next| video.waits_for(next)) {
                break;
            }
            count += 1;
        }
        Ok(match &self.states[track].contents {
            Contents::Video(video) => video.shown(unit, count),
            _ => unit,
        })
    }

    /// Finds the last unit at or before another one in which a track has something.
    /// At the end of a file that was cut, the last one can be without it.
    fn find_part(&mut self, track: usize, wanted: u64) -> Result<u64> {
        const FAR: u64 = 250;
        for unit in (wanted.saturating_sub(FAR)..=wanted).rev() {
            if self.start_of(track, unit)?.is_some() {
                return Ok(unit);
            }
        }
        Ok(wanted)
    }

    /// Reads the start of a part of a track, or returns `None` if it has nothing in
    /// this edit unit.
    fn start_of(&mut self, track: usize, unit: u64) -> Result<Option<Vec<u8>>> {
        let share = u64::from(self.states[track].share);
        let data = match &self.states[track].place {
            Place::Clip(clip) => clip.read(&mut self.source, unit, HEAD)?.1,
            &Place::Mixed(container) => {
                let number = self.states[track].number;
                let frames = &mut self.containers[container].frames;
                let Some(mut cursor) = frames.find(&mut self.source, unit / share)? else {
                    return Ok(None);
                };
                loop {
                    let element = frames.map.next(&mut self.source, &mut cursor)?;
                    let Some(element) = element.filter(|found| found.unit <= unit / share) else {
                        return Ok(None);
                    };
                    if element.number == number && u64::from(element.nth) == unit % share {
                        let size = element.klv.length.min(HEAD);
                        break klv::read(&mut self.source, element.klv.value, size)?;
                    }
                }
            }
        };
        Ok(Some(data).filter(|data| !data.is_empty()))
    }

    /// Looks at the start of a picture.
    fn look(&mut self, track: usize, unit: u64) -> Result<Option<Picture>> {
        let data = self.start_of(track, unit)?;
        let is_indexed_key = self.is_indexed_key(track, unit as i64);
        Ok(match (&mut self.states[track].contents, data) {
            (Contents::Video(video), Some(data)) => Some(video.look(&data, is_indexed_key)),
            _ => None,
        })
    }
}
