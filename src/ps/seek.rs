//! Finding places by their time. There is no index, so this looks at the times
//! in several places of the file.

use super::{Demuxer, Key, Kind, Packets, Start};
use crate::frames::{Frame, precise_time};
use crate::ts::is_sound_or_video;
use crate::{Codec, Result, TrackKind};

/// Reading everything is faster over short distances.
const SHORT: u64 = 256 << 10;

/// What to look at first when going back.
const FIRST_STEP: u64 = 1 << 20;

/// Whether a picture of MPEG-1 or MPEG-2 comes without a sequence header.
fn lacks_header(frame: &Frame) -> bool {
    frame.display.is_some() && !frame.data.starts_with(&[0, 0, 1, 0xb3])
}

impl<P: Packets> Demuxer<P> {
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
        self.finds_segments = false;
        let found = self.find_key(lead, time);
        self.finds_segments = true;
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
        self.go_to(found.map_or(0, |key| key.position));
        Ok(())
    }

    /// Finds the last key packet of a track at or before a time.
    fn find_key(&mut self, track: usize, time: i64) -> Result<Option<Key>> {
        for segment in (0..self.segments.len()).rev() {
            let this = &self.segments[segment];
            if segment > 0 && (this.offset > time || this.start.is_none()) {
                continue;
            }
            if let Some(found) = self.find_key_in(segment, track, time)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn find_key_in(&mut self, segment: usize, track: usize, time: i64) -> Result<Option<Key>> {
        let first = self.segments[segment].position;
        let end = self.end_of(segment);
        let mut low = first;
        let mut high = end;
        while high.saturating_sub(low) > SHORT {
            let middle = low + (high - low) / 2;
            match self.time_near(segment, middle, high)? {
                Some(there) if there <= time => low = middle,
                _ => high = middle,
            }
        }
        if let Some(found) = self.last_key(segment, low, end, time, track)? {
            return Ok(Some(found));
        }
        // It is further back. Look at more and more.
        let mut distance = FIRST_STEP;
        while low > first {
            let from = low.saturating_sub(distance).max(first);
            if let Some(found) = self.last_key(segment, from, low, time, track)? {
                return Ok(Some(found));
            }
            low = from;
            distance = distance.saturating_mul(2);
        }
        Ok(None)
    }

    /// The first time from a position on, of any video or sound.
    fn time_near(&mut self, segment: usize, mut position: u64, end: u64) -> Result<Option<i64>> {
        while position < end {
            let Some(item) = self.packs.next(&mut position)? else {
                break;
            };
            let Kind::Packet(id, header, range) = item.kind else {
                continue;
            };
            let Some(time) = header.decoding.or(header.presentation) else {
                continue;
            };
            let data = self.packs.contents(range);
            let route = self.route(id, &header, data);
            let is_useful = route.is_some_and(|route| {
                let mut tracks = self.tracks.iter();
                tracks.any(|track| track.id == route.id && is_sound_or_video(track))
            });
            if is_useful && item.position < end {
                return Ok(self.segments[segment].time(time));
            }
        }
        Ok(None)
    }

    /// Finds the last key packet at or before a time among those that start
    /// between two places.
    fn last_key(
        &mut self,
        segment: usize,
        from: u64,
        end: u64,
        time: i64,
        track: usize,
    ) -> Result<Option<Key>> {
        // The times of this can start a bit earlier than its parts.
        let is_pcm = self.tracks[track].codec == Codec::Pcm;
        let is_video = self.tracks[track].kind() == TrackKind::Video;
        let mut found = None;
        // The last key packet, and how many started in the same place.
        let mut last = (u64::MAX, 0);
        let mut is_first = P::HAS_ROUGH_CLOCK && from > self.segments[segment].position;
        // Key pictures of the PSP can lack a time, so this needs one from before them.
        let from = match self.packs.is_psp() {
            true => from.saturating_sub(FIRST_STEP),
            false => from,
        };
        self.go_to(from.max(self.segments[segment].position));
        loop {
            let goes_on = self.read_item()?;
            while let Some(next) = self.frames.pop_front() {
                let frame = &next.frame;
                if next.segment != segment || frame.offset >= end {
                    return Ok(found);
                }
                let times = &self.segments[segment];
                let presentation = times.time_of(frame);
                let decoding = frame.decoding.and_then(|time| times.time(time));
                if decoding.or(presentation).is_some_and(|there| there > time) {
                    return Ok(found);
                }
                // The headers of the first picture can be in a packet before this part.
                let is_partial = std::mem::take(&mut is_first) && lacks_header(frame);
                if !frame.is_key || is_partial {
                    continue;
                }
                last = match last {
                    (position, count) if position == frame.offset => (position, count + 1),
                    _ => (frame.offset, 0),
                };
                // Sound can only go on where the file tells a time.
                let is_start = is_video || is_pcm || frame.delay == 0;
                if is_start && presentation.is_some_and(|there| there <= time) {
                    found = precise_time(frame).map(|time| Key {
                        position: last.0,
                        skipped: last.1,
                        time,
                        decoding: frame.decoding,
                    });
                }
            }
            if !goes_on || self.segment != segment {
                return Ok(found);
            }
        }
    }
}
