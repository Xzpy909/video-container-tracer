//! Finding places by their time, with the index.

use std::io::{Read, Seek};

use super::{Contents, Demuxer};
use crate::frames::Framer;
use crate::{Result, TrackKind};

impl<R: Read + Seek> Demuxer<R> {
    pub fn seek(&mut self, time: i64) -> Result<()> {
        let selected = || (0..self.tracks.len()).filter(|&track| self.streams[track].is_selected);
        let of_kind = |kind| selected().find(|&track| self.tracks[track].kind() == kind);
        let lead = of_kind(TrackKind::Video).or_else(|| of_kind(TrackKind::Audio));
        let Some(lead) = lead.or_else(|| selected().next()) else {
            return Ok(());
        };
        let mut time = time;
        // The sound in DV follows its video.
        let lead = match (&self.streams[lead].contents, &self.dv) {
            (Contents::InVideo, Some((video, _))) => {
                // A frame that is cut off has none.
                let stream = &self.streams[*video];
                let is_whole = |entry: &super::Entry| entry.size > 0 && !entry.is_cut;
                if let Some(last) = stream.entries.iter().rposition(is_whole) {
                    time = time.min(stream.clock.time(stream.entries[last].units, 0));
                }
                *video
            }
            _ => lead,
        };
        let mut start = None;
        if self.tracks[lead].kind() == TrackKind::Video {
            let (entry, key_time) = self.find_key(lead, time)?;
            start = Some(entry);
            time = key_time;
        } else if self.tracks[lead].kind() == TrackKind::Audio {
            time = self.sound_before(lead, time)?;
        }
        self.packets.clear();
        self.now = time;
        for track in 0..self.streams.len() {
            match start.filter(|_| track == lead) {
                Some(entry) => {
                    self.go_to(track, entry);
                    self.streams[track].waits_for_key = true;
                }
                None => self.go_to_time(track, time)?,
            }
        }
        Ok(())
    }

    /// At the end of a track with sound, there is still the last packet. Returns a
    /// time for that, or the same time if it is earlier.
    fn sound_before(&mut self, track: usize, time: i64) -> Result<i64> {
        /// Times are rounded, and headers are not exact.
        const TOLERANCE: i64 = 100_000;
        let stream = &self.streams[track];
        let Some(last) = stream.entries.last() else {
            return Ok(time);
        };
        let start = stream.clock.time(last.units, 0);
        if time < start {
            return Ok(time);
        }
        let end = match stream.clock.size {
            0 => stream.clock.time(last.units + 1, 0),
            _ => stream.clock.time(last.units, last.size.into()),
        };
        let time = time.min(end - TOLERANCE).max(start);
        // It may end with something else.
        self.packets.clear();
        self.go_to_time(track, time)?;
        while self.streams[track].next < self.streams[track].entries.len() {
            self.read_entry(track)?;
        }
        Ok(if self.packets.is_empty() { start } else { time })
    }

    /// Reads a track from an entry on.
    fn go_to(&mut self, track: usize, entry: usize) {
        let stream = &mut self.streams[track];
        stream.next = entry;
        stream.waits_for_key = false;
        stream.until = None;
        match &mut stream.contents {
            Contents::Video(video, _) => video.reset(),
            Contents::Sound(framer) => **framer = Framer::new(self.tracks[track].codec),
            _ => {}
        }
    }

    /// Goes to the first packet of a track that does not end before a time, or
    /// for video, to the next key packet.
    fn go_to_time(&mut self, track: usize, time: i64) -> Result<()> {
        let stream = &self.streams[track];
        let after = |before: i64| {
            let entries = &stream.entries;
            entries.partition_point(|entry| stream.clock.time(entry.units, 0) < before)
        };
        let is_video = matches!(stream.contents, Contents::Video(..));
        let entry = match stream.contents {
            Contents::File(_) => 0,
            Contents::Xsub => {
                let (mut low, mut high) = (0, stream.entries.len());
                while low < high {
                    let middle = low + (high - low) / 2;
                    match self.subtitle_times(track, middle)? {
                        Some((_, end)) if end > time => high = middle,
                        _ => low = middle + 1,
                    }
                }
                low
            }
            Contents::Video(..) => after(time),
            // The frame can start in the entry before.
            _ => after(time.saturating_add(1)).saturating_sub(2),
        };
        self.go_to(track, entry);
        let stream = &mut self.streams[track];
        stream.waits_for_key = is_video;
        let is_sound = self.tracks[track].kind() == TrackKind::Audio;
        stream.until = is_sound.then_some(time);
        Ok(())
    }

    /// For a track that is selected while others are read.
    pub(super) fn start_near(&mut self, track: usize) {
        let now = self.now;
        // Only subtitles need the file for this. They start again at worst.
        if self.go_to_time(track, now).is_err() {
            self.go_to(track, 0);
        }
        self.streams[track].waits_for_key = false;
    }

    /// Finds the last key packet of a video track at or before a time, or the
    /// first one. Returns its entry and when it is shown.
    fn find_key(&mut self, track: usize, time: i64) -> Result<(usize, i64)> {
        let stream = &self.streams[track];
        let entries = &stream.entries;
        let mut end = entries.partition_point(|entry| stream.clock.time(entry.units, 0) <= time);
        while let Some(entry) = self.key_before(track, end) {
            // The index can be wrong, and the picture can be shown after others.
            if let Some(there) = self.key_time(track, entry)? {
                if there <= time {
                    return Ok((entry, there));
                }
            }
            end = entry;
        }
        // The first one may be later.
        let count = self.streams[track].entries.len();
        let first = (0..count).find(|&entry| self.key_before(track, entry + 1) == Some(entry));
        let entry = first.unwrap_or(0);
        let there = self.key_time(track, entry)?;
        let stream = &self.streams[track];
        let units = stream.entries.get(entry).map_or(0, |entry| entry.units);
        Ok((entry, there.unwrap_or(stream.clock.time(units, 0))))
    }

    fn key_before(&self, track: usize, end: usize) -> Option<usize> {
        let stream = &self.streams[track];
        let is_key = |entry: &super::Entry| entry.size > 0 && (entry.is_key || !stream.has_keys);
        stream.entries[..end].iter().rposition(is_key)
    }

    /// When the picture at an entry is shown, or `None` if it is not a key.
    fn key_time(&mut self, track: usize, entry: usize) -> Result<Option<i64>> {
        self.go_to(track, entry);
        self.packets.clear();
        while self.packets.is_empty()
            && self.streams[track].next < self.streams[track].entries.len()
        {
            self.read_entry(track)?;
        }
        let first = self.packets.front().filter(|packet| packet.is_key);
        let time = first.and_then(|packet| packet.time);
        self.packets.clear();
        Ok(time)
    }
}
