//! Finding places by their time. There is an index in some files of GXF, but it is
//! coarse, so this works without it.

use std::io::{Read, Seek};

use super::{Demuxer, Start};
use crate::{Result, TrackKind};

/// How much earlier than a picture the sound for its time can be in the file.
const BEFORE: i64 = 1_500_000_000;

/// Smaller parts of the file are read from start to end.
const SMALL: u64 = 256 << 10;

impl<R: Read + Seek> Demuxer<R> {
    pub fn seek(&mut self, time: i64) -> Result<()> {
        let selected = || (0..self.tracks.len()).filter(|&track| self.states[track].is_selected);
        let of_kind = |kind| selected().find(|&track| self.tracks[track].kind() == kind);
        let lead = of_kind(TrackKind::Video).or_else(|| of_kind(TrackKind::Audio));
        let Some(lead) = lead.or_else(|| selected().next()) else {
            return Ok(());
        };
        let is_video = self.tracks[lead].kind() == TrackKind::Video;
        let (offset, there) = match is_video {
            true => self.find_key(lead, time)?,
            false => self.last_before(lead, time)?,
        };
        let is_alone = self.states.iter().filter(|state| state.is_selected).count() == 1;
        let from = match is_alone {
            true => offset,
            false => self
                .place_before(lead, there.saturating_sub(BEFORE))?
                .min(offset),
        };
        self.go_to(from);
        for (index, state) in self.states.iter_mut().enumerate() {
            state.reset(match self.tracks[index].kind() {
                TrackKind::Video => Start::AtKey(offset),
                _ if index == lead => Start::After(there.saturating_add(1)),
                _ => Start::After(if is_video { there } else { time.max(there) }),
            });
        }
        Ok(())
    }

    fn go_to(&mut self, position: u64) {
        self.chunks.go_to(position);
        self.packets.clear();
        for state in &mut self.states {
            state.reset(Start::Now);
        }
    }

    /// When the next packet of a track from a position on starts, and where it is.
    fn next_of(&mut self, track: usize, position: u64) -> Result<Option<(u64, i64)>> {
        self.chunks.go_to(position);
        while let Some(chunk) = self.chunks.next_chunk()? {
            if chunk.stream == self.states[track].stream {
                return Ok(Some((chunk.offset, self.span(track, &chunk).0)));
            }
        }
        Ok(None)
    }

    /// Finds a place where the next packet of a track is not after a time, and close
    /// to it. If there is none, this is the start.
    fn place_before(&mut self, track: usize, time: i64) -> Result<u64> {
        let (mut low, mut high) = (self.first, self.chunks.source.length());
        while high.saturating_sub(low) > SMALL {
            let middle = low + (high - low) / 2;
            match self.next_of(track, middle)? {
                Some((_, there)) if there <= time => low = middle,
                _ => high = middle,
            }
        }
        Ok(low)
    }

    /// Finds the last packet of a track that starts at or before a time, or the first
    /// one. Returns its place and when it starts.
    fn last_before(&mut self, track: usize, time: i64) -> Result<(u64, i64)> {
        let place = self.place_before(track, time)?;
        let mut best = self.next_of(track, place)?;
        while let Some(chunk) = self.chunks.next_chunk()? {
            if chunk.stream != self.states[track].stream {
                continue;
            }
            let start = self.span(track, &chunk).0;
            if start > time {
                break;
            }
            best = Some((chunk.offset, start));
        }
        Ok(best.unwrap_or((self.first, 0)))
    }

    /// Finds the last key packet of a video track that is shown at or before a time,
    /// or the first one. Returns its place and when it is shown.
    fn find_key(&mut self, track: usize, time: i64) -> Result<(u64, i64)> {
        let stream = self.states[track].stream;
        let mut start = self.place_before(track, time)?;
        // The end of the part to look at. At first, that depends on the time.
        let mut end = None;
        let mut size = SMALL * 4;
        loop {
            let mut keys = Vec::new();
            self.chunks.go_to(start);
            while let Some(chunk) = self.chunks.next_chunk()? {
                if end.is_some_and(|end| chunk.offset >= end) {
                    break;
                }
                if chunk.stream != stream {
                    continue;
                }
                if end.is_none() && self.span(track, &chunk).0 > time {
                    break;
                }
                if chunk.is_key != Some(false) {
                    keys.push(chunk.offset);
                }
            }
            for &key in keys.iter().rev() {
                // The file can be wrong, and the picture can be shown after others.
                if let Some(there) = self.key_time(track, key)?.filter(|&there| there <= time) {
                    return Ok((key, there));
                }
            }
            if start <= self.first {
                break;
            }
            end = Some(start);
            start = start.saturating_sub(size).max(self.first);
            size *= 2;
        }
        self.chunks.go_to(self.first);
        while let Some(chunk) = self.chunks.next_chunk()? {
            if chunk.stream == stream && chunk.is_key != Some(false) {
                let after = self.chunks.position();
                if let Some(there) = self.key_time(track, chunk.offset)? {
                    return Ok((chunk.offset, there));
                }
                self.chunks.go_to(after);
            }
        }
        Ok((self.first, 0))
    }

    /// When the picture at a place is shown, or `None` if it is not a key.
    fn key_time(&mut self, track: usize, position: u64) -> Result<Option<i64>> {
        self.go_to(position);
        while self.packets.is_empty() {
            let Some(chunk) = self.chunks.next_chunk()? else {
                self.finish(track);
                break;
            };
            if chunk.stream == self.states[track].stream {
                self.read_chunk(track, &chunk)?;
            }
        }
        let first = self.packets.front().filter(|packet| packet.is_key);
        let time = first.and_then(|packet| packet.time);
        self.packets.clear();
        Ok(time)
    }
}
