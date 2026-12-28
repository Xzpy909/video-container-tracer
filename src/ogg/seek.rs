//! Finding places by their time, and where joined files start. There is no index,
//! but the positions of pages make it easy to look in several places of the file.

use std::collections::HashMap;
use std::io::{Read, Seek};

use super::pages::{MAX_PAGE, Page};
use super::{Demuxer, Found, MAX_LINKS, Start, stream};
use crate::{Result, TrackKind};

/// Reading everything is faster over short distances.
const SHORT: u64 = 128 << 10;

/// What to look at first when going back.
const FIRST_STEP: u64 = 1 << 20;

/// In how many places to look for joined files. Those between two of them are only
/// found while reading, if their streams have the same numbers.
const PLACES: u64 = 16;

impl<R: Read + Seek> Demuxer<R> {
    /// Finds the other links of the file.
    pub(super) fn find_links(&mut self) -> Result<()> {
        let length = self.pages.length();
        // Before this, everything belongs to the last link that was found.
        let mut from = self.links[0].contents;
        // The numbers of the last pages before it.
        let mut seen: HashMap<u32, u32> = HashMap::new();
        for number in 1..=PLACES {
            let page = if number < PLACES {
                self.pages.go_to(length / PLACES * number);
                self.pages.next_header()?
            } else {
                self.last_page()?
            };
            let Some(page) = page else {
                continue;
            };
            while from < page.offset && !self.belongs(&page, &mut seen) {
                let Some(start) = self.find_start(from, &page, &mut seen)? else {
                    break;
                };
                if self.links.len() >= MAX_LINKS {
                    return Ok(());
                }
                match self.add(start)? {
                    Found::Nothing | Found::Streams => from = start + 1,
                    Found::Link => {
                        seen.clear();
                        // Without contents, the next one follows at once.
                        let last = &self.links[self.links.len() - 1];
                        from = (start + 1).max(last.contents.min(page.offset));
                    }
                }
            }
            from = from.max(page.offset);
        }
        Ok(())
    }

    fn last_page(&mut self) -> Result<Option<Page>> {
        let from = self.pages.length().saturating_sub(2 * MAX_PAGE);
        self.pages.go_to(from);
        let mut last = None;
        while let Some(page) = self.pages.next_header()? {
            last = Some(page);
        }
        Ok(last)
    }

    /// Whether a page is in the last link that was found, and not in one after it.
    fn belongs(&self, page: &Page, seen: &mut HashMap<u32, u32>) -> bool {
        let mut streams = self.links.last().into_iter().flat_map(|link| &link.streams);
        let last = seen.entry(page.serial).or_insert(0);
        let is_known = streams.any(|stream| stream.serial == page.serial);
        let belongs = is_known && page.sequence >= *last;
        if belongs {
            *last = page.sequence;
        }
        belongs
    }

    /// Finds the first page of a stream between a place and a page that does not
    /// belong to what is there.
    fn find_start(
        &mut self,
        mut low: u64,
        page: &Page,
        seen: &mut HashMap<u32, u32>,
    ) -> Result<Option<u64>> {
        let from = low;
        let mut high = page.offset;
        while high - low > SHORT {
            let middle = low + (high - low) / 2;
            self.pages.go_to(middle);
            match self.pages.next_header()? {
                Some(page) if page.offset < high && self.belongs(&page, seen) => {
                    low = page.offset;
                }
                _ => high = middle,
            }
        }
        self.pages.go_to(low);
        while let Some(found) = self.pages.next_header()? {
            if found.offset > page.offset {
                break;
            }
            if found.is_first && found.offset > from {
                return Ok(Some(found.offset));
            }
        }
        Ok(None)
    }

    pub fn seek(&mut self, time: i64) -> Result<()> {
        let is_selected = |&track: &usize| self.choices[track].is_selected;
        let selected: Vec<usize> = (0..self.tracks.len()).filter(is_selected).collect();
        if selected.is_empty() {
            return Ok(());
        }
        let link = self.links.partition_point(|link| link.base <= time);
        let link = link.saturating_sub(1);
        let find = |kind: TrackKind| {
            let streams = self.links[link].streams.iter().enumerate();
            let mut found = streams.filter(|(_, stream)| {
                let track = stream.track.filter(|track| selected.contains(track));
                stream.is_timed() && track.is_some_and(|track| self.tracks[track].kind() == kind)
            });
            found.next().map(|(index, _)| index)
        };
        let lead = find(TrackKind::Video).or_else(|| find(TrackKind::Audio));
        let Some(lead) = lead else {
            // Subtitles have gaps of any length.
            self.go_to(self.links[link].start);
            for choice in &mut self.choices {
                choice.start = Start::AtTime(time);
            }
            return Ok(());
        };
        let track = self.links[link].streams[lead].track;

        // The search only needs that track.
        let before = self.choices.clone();
        for (index, choice) in self.choices.iter_mut().enumerate() {
            choice.is_selected = Some(index) == track;
            choice.start = Start::Now;
        }
        let found = self.find_key(link, lead, time);
        for (choice, before) in self.choices.iter_mut().zip(before) {
            choice.is_selected = before.is_selected;
        }
        let Some((place, there)) = found? else {
            self.go_to(self.links[link].start);
            for choice in &mut self.choices {
                choice.start = Start::AtKey;
            }
            return Ok(());
        };
        // What the other tracks have for the same time can come before it.
        let mut from = stream::offset(place);
        for index in 0..self.links[link].streams.len() {
            let stream = &self.links[link].streams[index];
            let is_selected = stream
                .track
                .is_some_and(|track| self.choices[track].is_selected);
            if is_selected && stream.is_timed() {
                from = from.min(self.place_before(link, index, there)?);
            }
        }
        // The page before that has the start of packets, and what the times count on
        // from.
        let start = self.links[link].start;
        self.go_to(from.saturating_sub(MAX_PAGE).max(start));
        for (index, choice) in self.choices.iter_mut().enumerate() {
            choice.start = if Some(index) == track {
                Start::At(place)
            } else {
                Start::AtTime(there)
            };
        }
        Ok(())
    }

    /// Finds the last key packet of a stream at or before a time. Returns its place
    /// and its time.
    fn find_key(&mut self, link: usize, stream: usize, time: i64) -> Result<Option<(u64, i64)>> {
        let start = self.links[link].start;
        let low = self.place_before(link, stream, time)?;
        let mut low = low.saturating_sub(MAX_PAGE).max(start);
        if let Some(found) = self.last_key(link, low, u64::MAX, time)? {
            return Ok(Some(found));
        }
        // It is further back. Look at more and more.
        let mut distance = FIRST_STEP;
        while low > start {
            let from = low.saturating_sub(distance).max(start);
            // The first packets there may have been without their start before.
            let end = low.saturating_add(2 * MAX_PAGE);
            if let Some(found) = self.last_key(link, from, end, time)? {
                return Ok(Some(found));
            }
            low = from;
            distance = distance.saturating_mul(2);
        }
        Ok(None)
    }

    /// Finds a place shortly before the pages of a stream with a time.
    fn place_before(&mut self, link: usize, stream: usize, time: i64) -> Result<u64> {
        let (mut low, mut high, time) = {
            let link = &self.links[link];
            let time = time.saturating_sub(link.base).saturating_add(link.first);
            (link.contents.min(link.end), link.end, time)
        };
        while high - low > SHORT {
            let middle = low + (high - low) / 2;
            match self.time_near(link, stream, middle, high)? {
                Some(there) if there <= time => low = middle,
                _ => high = middle,
            }
        }
        Ok(low)
    }

    /// The time of the first page of a stream between two places.
    fn time_near(
        &mut self,
        link: usize,
        stream: usize,
        position: u64,
        end: u64,
    ) -> Result<Option<i64>> {
        let stream = &self.links[link].streams[stream];
        self.pages.go_to(position);
        while let Some(page) = self.pages.next_header()? {
            if page.offset >= end {
                break;
            }
            // Some programs leave out the position of a page in the middle.
            let is_same = page.serial == stream.serial && page.granule != Some(0);
            if let Some(time) = stream.page_time(&page).filter(|_| is_same) {
                return Ok(Some(time));
            }
        }
        Ok(None)
    }

    /// Finds the last key packet at or before a time among those that start between
    /// two places. Only one track is selected.
    fn last_key(
        &mut self,
        link: usize,
        from: u64,
        end: u64,
        time: i64,
    ) -> Result<Option<(u64, i64)>> {
        let mut found: Option<(u64, i64)> = None;
        self.go_to(from);
        loop {
            let goes_on = self.read_page()? && self.link == link;
            while let Some(packet) = self.packets.pop_front() {
                let decoding = packet.decode_time.or(packet.time);
                if stream::offset(packet.offset) >= end
                    || decoding.is_some_and(|there| there > time)
                {
                    return Ok(found);
                }
                // One packet of the file can have several frames. Reading goes on at
                // the first one.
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
