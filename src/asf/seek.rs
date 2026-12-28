//! Finding places by their time. All data packets have the same size, so this works
//! without an index. If there is one, it saves reading backwards.

use std::io::{Read, Seek};

use super::file::{Loaded, read};
use super::header::{OBJECT, SIMPLE_INDEX, u64_at};
use super::{Contents, Demuxer, MS, Place};
use crate::windows::u32_at;
use crate::{Result, TrackKind};

/// The times of streams are mixed, and those of pictures with B-frames too. They
/// are not further apart than this, in nanoseconds.
const MIXED: i64 = 1_000 * MS;

/// How much to read for a time. If a track pauses for longer, the times of others
/// count.
const NEAR: u64 = 4 << 20;

/// How much to read at once when going backwards.
const PART: u64 = 256 << 10;

/// For each time in regular steps, the data packet with the last key picture before
/// it.
pub(super) struct Index {
    /// In nanoseconds.
    interval: i64,
    packets: Vec<u32>,
}

impl Index {
    /// Reads the contents of an index object.
    fn parse(data: &[u8]) -> Option<Index> {
        const ENTRY: usize = 6;
        let interval = u64_at(data, 16)?.checked_mul(100)?;
        let count = u32_at(data, 28)? as usize;
        let entries = data.get(32..)?.chunks_exact(ENTRY).take(count);
        let packets: Vec<_> = entries.filter_map(|entry| u32_at(entry, 0)).collect();
        // If it is always the same place, it was not really written.
        let is_useful = packets.is_sorted() && packets.first() != packets.last();
        (interval > 0 && is_useful).then_some(Index {
            interval: i64::try_from(interval).ok()?,
            packets,
        })
    }

    /// The number of a data packet with a key picture, and a time. All key pictures
    /// between them are after that data packet.
    fn before(&self, time: i64, preroll: i64) -> Option<(u32, i64)> {
        let entry = usize::try_from(time.max(0) / self.interval).ok()?;
        let entry = entry.min(self.packets.len() - 1);
        // Some programs count from the start of the preroll, others from its end.
        let from = (entry as i64).saturating_mul(self.interval);
        Some((self.packets[entry], from.saturating_sub(preroll)))
    }
}

impl<R: Read + Seek> Demuxer<R> {
    /// Finds the indexes after the data. There is one for each video track.
    pub(super) fn find_indexes(&mut self, mut at: u64) -> Result<()> {
        let is_video = |track: &usize| self.tracks[*track].kind() == TrackKind::Video;
        let mut tracks: Vec<_> = (0..self.tracks.len()).filter(is_video).collect();
        tracks.sort_by_key(|&track| self.tracks[track].id());
        self.indexes.resize_with(self.tracks.len(), || None);
        let mut tracks = tracks.into_iter();
        while at < self.file.source.length() {
            let start = read(&mut self.file.source, at, OBJECT as u64)?;
            let Some(size) = u64_at(&start, 16).filter(|&size| size >= OBJECT as u64) else {
                break;
            };
            if start.starts_with(&SIMPLE_INDEX) {
                let Some(track) = tracks.next() else {
                    break;
                };
                let contents = at + OBJECT as u64;
                let data = read(&mut self.file.source, contents, size - OBJECT as u64)?;
                self.indexes[track] = Index::parse(&data);
            }
            at = at.saturating_add(size);
        }
        Ok(())
    }

    pub fn seek(&mut self, time: i64) -> Result<()> {
        let is_readable =
            |&track: &usize| self.streams[track].is_selected && !self.streams[track].is_encrypted;
        let tracks: Vec<_> = (0..self.tracks.len()).filter(is_readable).collect();
        let kind = |track: usize| self.tracks[track].kind();
        let of_kind = |wanted| tracks.iter().copied().find(|&track| kind(track) == wanted);
        let lead = of_kind(TrackKind::Video).or_else(|| of_kind(TrackKind::Audio));
        let Some(lead) = lead else {
            // Such tracks have gaps of any length.
            self.reset();
            self.file.position = self.file.start;
            for &track in &tracks {
                self.streams[track].from_time = Some(time);
            }
            return Ok(());
        };
        let (place, time) = self.find_key(lead, time)?;
        let mut places = Vec::new();
        for track in tracks {
            // The other tracks can be before or after it in the file.
            let from = match self.tracks[track].kind() {
                _ if track == lead => Some(place),
                TrackKind::Video | TrackKind::Audio => {
                    let after = self.first_after(track, time.saturating_add(MIXED))?;
                    let found = self.last_before(track, (after, 0), time, false)?;
                    found.map(|(place, _)| place)
                }
                _ => None,
            };
            places.push((track, from));
        }
        self.reset();
        self.file.position = place.0;
        for (track, from) in places {
            let is_video = self.tracks[track].kind() == TrackKind::Video;
            let is_playing = is_video || self.tracks[track].kind() == TrackKind::Audio;
            let stream = &mut self.streams[track];
            stream.waits_for_key = is_video;
            match from {
                Some(from) => {
                    stream.from = from;
                    self.file.position = self.file.position.min(from.0);
                }
                // It starts later.
                None if is_playing => {}
                None => stream.from_time = Some(time),
            }
        }
        Ok(())
    }

    /// Finds the last key of a track at or before a time, or the first one. Returns
    /// its place and when it is shown.
    fn find_key(&mut self, track: usize, time: i64) -> Result<(Place, i64)> {
        let can_wait = match &self.streams[track].contents {
            Contents::Video(video, _) => video.can_wait(),
            _ => false,
        };
        let mut before = (self.first_after(track, time.saturating_add(MIXED))?, 0);
        while let Some((place, stored)) = self.last_before(track, before, time, true)? {
            // It can be shown later than the file says.
            let shown = match can_wait {
                true => self.shown_time(track, place)?.unwrap_or(stored),
                false => stored,
            };
            if shown <= time {
                return Ok((place, shown));
            }
            before = place;
        }
        // The first one is later.
        self.file.position = self.file.start;
        while let Some(loaded) = self.load()? {
            let starts = self.starts(track, &loaded, true);
            if let Some(&(place, stored)) = starts.first() {
                let shown = match can_wait {
                    true => self.shown_time(track, place)?.unwrap_or(stored),
                    false => stored,
                };
                return Ok((place, shown));
            }
        }
        Ok(((self.file.start, 0), time))
    }

    /// When the picture at a place is shown.
    fn shown_time(&mut self, track: usize, place: Place) -> Result<Option<i64>> {
        self.reset();
        self.file.position = place.0;
        let selected: Vec<_> = self.streams.iter().map(|s| s.is_selected).collect();
        for (other, stream) in self.streams.iter_mut().enumerate() {
            stream.is_selected = other == track;
            stream.from = place;
        }
        let mut result = Ok(true);
        while self.packets.is_empty() && matches!(result, Ok(true)) {
            result = self.read_on();
        }
        for (stream, is_selected) in self.streams.iter_mut().zip(selected) {
            stream.is_selected = is_selected;
        }
        let time = self.packets.front().and_then(|packet| packet.time);
        self.reset();
        result.map(|_| time)
    }

    /// The media objects of a track that start in a data packet, with their times in
    /// the file.
    fn starts(&self, track: usize, loaded: &Loaded, only_keys: bool) -> Vec<(Place, i64)> {
        let is_video = self.tracks[track].kind() == TrackKind::Video;
        let number = self.streams[track].number;
        let payloads = loaded.payloads.iter().enumerate();
        payloads
            .filter(|(_, payload)| payload.stream == number && payload.start == 0)
            .filter(|(_, payload)| !payload.data.is_empty())
            .filter(|(_, payload)| payload.is_key || !is_video || !only_keys)
            .map(|(at, payload)| ((loaded.offset, at), self.time_of(payload)))
            .collect()
    }

    /// Finds a data packet from which on a track is later than a time, and before
    /// which it is not.
    fn first_after(&mut self, track: usize, time: i64) -> Result<u64> {
        let size = u64::from(self.file.packet_size);
        let (mut low, mut high) = (
            0,
            (self.file.end - self.file.start.min(self.file.end)).div_ceil(size),
        );
        while low < high {
            let middle = low + (high - low) / 2;
            match self.time_near(track, self.file.start + middle * size)? {
                Some(there) if there <= time => low = middle + 1,
                _ => high = middle,
            }
        }
        Ok((self.file.start + low * size).min(self.file.end))
    }

    /// The next time of a track after a place.
    fn time_near(&mut self, track: usize, from: u64) -> Result<Option<i64>> {
        self.file.position = from;
        let mut other = None;
        while self.file.position < from.saturating_add(NEAR) {
            let Some(loaded) = self.load()? else {
                // The track has ended.
                return Ok(None);
            };
            if let Some(&(_, time)) = self.starts(track, &loaded, false).first() {
                return Ok(Some(time));
            }
            let mut starts = loaded.payloads.iter().filter(|payload| payload.start == 0);
            other = other.or_else(|| starts.next().map(|payload| self.time_of(payload)));
        }
        Ok(other)
    }

    /// Finds the last media object of a track that is before a place and not later
    /// than a time. `only_keys` leaves out pictures that are not keys.
    fn last_before(
        &mut self,
        track: usize,
        before: Place,
        time: i64,
        only_keys: bool,
    ) -> Result<Option<(Place, i64)>> {
        let size = u64::from(self.file.packet_size);
        let step = PART.div_ceil(size) * size;
        let index = self.indexes[track].as_ref().filter(|_| only_keys);
        let mut hint = index.and_then(|index| index.before(time, self.base.saturating_mul(MS)));
        // With the data packet itself.
        let mut end = before.0.saturating_add(size).min(self.file.end);
        // Parts start where data packets do.
        end = self.file.start + (end - self.file.start.min(end)).div_ceil(size) * size;
        while end > self.file.start {
            let start = end.saturating_sub(step).max(self.file.start);
            self.file.position = start;
            let mut found = None;
            let mut earliest = i64::MAX;
            while self.file.position < end {
                let Some(loaded) = self.load()? else {
                    break;
                };
                for (place, there) in self.starts(track, &loaded, false) {
                    earliest = earliest.min(there);
                    let is_wanted = !only_keys || self.is_key(&loaded, place.1);
                    if is_wanted && place < before && there <= time {
                        found = Some((place, there));
                    }
                }
            }
            if found.is_some() {
                return Ok(found);
            }
            end = start;
            // Between the time of the index and this, there is no key.
            if let Some((packet, _)) = hint.filter(|&(_, from)| earliest < from - MIXED) {
                hint = None;
                end = end.min(self.file.start + (u64::from(packet) + 1) * size);
            }
        }
        Ok(None)
    }

    fn is_key(&self, loaded: &Loaded, payload: usize) -> bool {
        let payload = &loaded.payloads[payload];
        let is_video = |track: usize| self.tracks[track].kind() == TrackKind::Video;
        payload.is_key || !self.track_of(payload).is_some_and(is_video)
    }
}
