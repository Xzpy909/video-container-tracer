//! Index tables, which tell where each edit unit is, and in which order pictures
//! are shown.

use super::klv::{u16_at, u32_at, u64_at};

/// A part of the index of an essence container.
#[derive(Debug, Clone, Default)]
pub(super) struct Segment {
    pub index_id: u32,
    pub body_id: u32,
    pub rate: (u32, u32),
    start: u64,
    /// 0 if it is for all the rest.
    count: u64,
    /// If all edit units have the same size.
    size: u32,
    entries: Vec<Entry>,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    /// The picture to show at this place is this much later in the file.
    shift: i8,
    /// The upper bit tells that decoding can start here.
    flags: u8,
    /// From the start of the essence container.
    offset: u64,
}

impl Segment {
    pub fn parse(data: &[u8]) -> Option<Segment> {
        let mut segment = Segment::default();
        let mut rest = data;
        while let (Some(tag), Some(size)) = (u16_at(rest, 0), u16_at(rest, 2)) {
            let mut size = usize::from(size);
            let is_entries = tag == 0x3f0a;
            if is_entries {
                // Some programs write more than fits into the size.
                let count = u32_at(rest, 4)? as usize;
                let each = u32_at(rest, 8)? as usize;
                size = size.max(count.checked_mul(each)?.checked_add(8)?);
            }
            let value = &rest[4..];
            let value = &value[..size.min(value.len())];
            match tag {
                0x3f05 => segment.size = u32_at(value, 0)?,
                0x3f06 => segment.index_id = u32_at(value, 0)?,
                0x3f07 => segment.body_id = u32_at(value, 0)?,
                0x3f0b => segment.rate = (u32_at(value, 0)?, u32_at(value, 4)?),
                0x3f0c => segment.start = u64_at(value, 0)?,
                0x3f0d => segment.count = u64_at(value, 0)?,
                0x3f0a => {
                    let each = u32_at(value, 4)? as usize;
                    if each >= 11 {
                        let entries = value[8..].chunks_exact(each);
                        let entries = entries.map(|entry| Entry {
                            shift: entry[0] as i8,
                            flags: entry[2],
                            offset: u64_at(entry, 3).unwrap_or(0),
                        });
                        segment.entries = entries.collect();
                    }
                }
                _ => {}
            }
            rest = rest.get(4 + size..).unwrap_or(&[]);
        }
        // Unknown numbers are negative.
        segment.start = segment.start.min(i64::MAX as u64);
        if segment.count > i64::MAX as u64 {
            segment.count = 0;
        }
        (segment.size > 0 || !segment.entries.is_empty()).then_some(segment)
    }
}

/// Edit units that follow each other.
#[derive(Debug)]
struct Run {
    start: u64,
    /// `None` if it is for all the rest.
    count: Option<u64>,
    /// Where the first one is.
    offset: u64,
    size: u64,
    /// If they do not have the same size.
    entries: Vec<Entry>,
}

/// The index of an essence container.
#[derive(Debug, Default)]
pub(super) struct Index {
    runs: Vec<Run>,
}

impl Index {
    /// Puts segments together. Files often have some of them several times.
    pub fn new<'a>(segments: impl Iterator<Item = &'a Segment>) -> Index {
        let mut segments: Vec<_> = segments.collect();
        let is_open = |segment: &Segment| segment.count == 0 && segment.entries.is_empty();
        segments.sort_by_key(|segment| {
            // Of two with the same start, the longer one comes first.
            let count = match is_open(segment) {
                true => u64::MAX,
                false => segment.count.max(segment.entries.len() as u64),
            };
            (segment.start, std::cmp::Reverse(count))
        });
        let mut runs: Vec<Run> = Vec::new();
        // The units so far, and where the last one ends.
        let mut end = 0;
        let mut offset = 0u64;
        for segment in segments {
            if segment.start > end {
                break;
            }
            let skipped = end - segment.start;
            if segment.entries.is_empty() {
                let size = u64::from(segment.size);
                let count = segment
                    .count
                    .checked_sub(skipped)
                    .filter(|&count| count > 0);
                if count.is_none() && !is_open(segment) {
                    continue;
                }
                runs.push(Run {
                    start: end,
                    count,
                    offset,
                    size,
                    entries: Vec::new(),
                });
                let Some(count) = count else {
                    break;
                };
                end += count;
                offset = offset.saturating_add(size.saturating_mul(count));
                continue;
            }
            let mut entries = segment.entries.clone();
            let count = match segment.count {
                0 => entries.len() as u64,
                count => count,
            };
            // Avid has one for each field.
            if entries.len() as u64 / 2 == count && count > 1 {
                entries = entries.into_iter().step_by(2).collect();
            }
            let count = count.min(entries.len() as u64);
            if count <= skipped {
                continue;
            }
            // One more tells where the last unit ends.
            entries.truncate(count as usize + 1);
            entries.drain(..skipped as usize);
            offset = entries
                .get((count - skipped) as usize)
                .map_or(entries.last().map_or(0, |entry| entry.offset), |entry| {
                    entry.offset
                });
            runs.push(Run {
                start: end,
                count: Some(count - skipped),
                offset: 0,
                size: 0,
                entries,
            });
            end += count - skipped;
        }
        Index { runs }
    }

    fn run(&self, unit: u64) -> Option<(&Run, u64)> {
        let after = self.runs.partition_point(|run| run.start <= unit);
        let run = self.runs.get(after.checked_sub(1)?)?;
        let within = unit - run.start;
        run.count
            .is_none_or(|count| within < count)
            .then_some((run, within))
    }

    /// Where an edit unit starts in its essence container.
    pub fn offset(&self, unit: u64) -> Option<u64> {
        match self.run(unit) {
            Some((run, within)) if run.entries.is_empty() => {
                run.offset.checked_add(run.size.checked_mul(within)?)
            }
            Some((run, within)) => Some(run.entries[within as usize].offset),
            None => {
                // The end of the last one can be known.
                let last = self.runs.last()?;
                let count = last.count?;
                let is_end = unit == last.start + count;
                match last.entries.is_empty() {
                    _ if !is_end => None,
                    true => last.offset.checked_add(last.size.checked_mul(count)?),
                    false => Some(last.entries.get(count as usize)?.offset),
                }
            }
        }
    }

    /// The unit at or before a place in the essence container.
    pub fn unit_at(&self, offset: u64) -> Option<u64> {
        let start = |run: &Run| run.entries.first().map_or(run.offset, |entry| entry.offset);
        let after = self.runs.partition_point(|run| start(run) <= offset);
        let run = self.runs.get(after.checked_sub(1)?)?;
        let within = match run.entries.is_empty() {
            true => (offset - run.offset).checked_div(run.size)?,
            false => {
                let entries = &run.entries;
                (entries.partition_point(|entry| entry.offset <= offset) as u64).checked_sub(1)?
            }
        };
        run.count
            .is_none_or(|count| within < count)
            .then_some(run.start + within)
    }

    /// How many edit units there are, or `None` if the index is for all of them.
    pub fn count(&self) -> Option<u64> {
        match self.runs.last() {
            Some(last) => last.count.map(|count| last.start + count),
            None => Some(0),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// If all edit units have the same size.
    pub fn size(&self) -> Option<u64> {
        match &self.runs[..] {
            [run] if run.entries.is_empty() => Some(run.size),
            [first, rest @ ..] if first.size > 0 => {
                let is_same = |run: &Run| run.size == first.size;
                rest.iter().all(is_same).then_some(first.size)
            }
            _ => None,
        }
    }

    /// Whether the index says that decoding can start at a unit.
    pub fn is_key(&self, unit: u64) -> bool {
        self.run(unit).is_some_and(|(run, within)| {
            let entry = run.entries.get(within as usize);
            entry.is_some_and(|entry| entry.flags & 0x80 != 0)
        })
    }

    /// When each picture is shown, in edit units, if this is another order than in
    /// the file.
    pub fn order(&self) -> Option<Order> {
        // Units of the same size have no order of their own.
        if self.runs.iter().any(|run| run.entries.is_empty()) {
            return None;
        }
        let counted = |run: &Run| run.count.map_or(run.entries.len(), |count| count as usize);
        let entries = self.runs.iter();
        let entries = entries.flat_map(|run| run.entries.iter().take(counted(run)));
        let shifts: Vec<i64> = entries.map(|entry| entry.shift.into()).collect();
        if shifts.iter().all(|&shift| shift == 0) {
            return None;
        }
        const UNKNOWN: i64 = i64::MIN;
        let mut shown = vec![UNKNOWN; shifts.len()];
        for (unit, shift) in (0..).zip(shifts) {
            let stored = unit + shift;
            // At the start and end, some pictures may not be there.
            if let Some(place) = usize::try_from(stored)
                .ok()
                .and_then(|at| shown.get_mut(at))
            {
                if *place != UNKNOWN {
                    // Two at the same time.
                    return None;
                }
                *place = unit;
            }
        }
        let known = (0..).zip(&shown).filter(|&(_, &shown)| shown != UNKNOWN);
        let delay = known
            .map(|(stored, shown): (i64, _)| stored - shown)
            .max()?;
        let shown = shown
            .into_iter()
            .map(|shown| Some(shown).filter(|&shown| shown != UNKNOWN));
        Some(Order {
            shown: shown.collect(),
            delay: delay.max(0),
        })
    }
}

/// When pictures are shown.
#[derive(Debug)]
pub(super) struct Order {
    /// For each picture in the order of the file.
    pub shown: Vec<Option<i64>>,
    /// How much earlier than its place each picture is decoded.
    pub delay: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(start: u64, count: u64, size: u32, entries: &[(i8, u64)]) -> Segment {
        let entries = entries.iter().map(|&(shift, offset)| Entry {
            shift,
            flags: 0,
            offset,
        });
        Segment {
            start,
            count,
            size,
            entries: entries.collect(),
            ..Segment::default()
        }
    }

    fn offsets(segments: &[Segment]) -> Vec<Option<u64>> {
        let index = Index::new(segments.iter());
        (0..6).map(|unit| index.offset(unit)).collect()
    }

    #[test]
    fn segments_in_any_order() {
        let first = segment(0, 2, 0, &[(0, 0), (0, 10)]);
        let second = segment(2, 2, 0, &[(0, 30), (0, 35)]);
        let both = segment(0, 4, 0, &[(0, 0), (0, 10), (0, 30), (0, 35)]);
        let expected = [Some(0), Some(10), Some(30), Some(35), None, None];
        for segments in [
            vec![second.clone(), first.clone(), first.clone()],
            vec![first.clone(), both, second.clone()],
        ] {
            assert_eq!(offsets(&segments), expected);
            let index = Index::new(segments.iter());
            assert_eq!(index.count(), Some(4));
            let units = [0, 9, 10, 34, 99].map(|offset| index.unit_at(offset));
            assert_eq!(units, [0, 0, 1, 2, 3].map(Some));
        }
        // One is missing.
        assert_eq!(offsets(&[second]), [None; 6]);
    }

    #[test]
    fn equal_sizes() {
        let whole = segment(0, 0, 7, &[]);
        assert_eq!(offsets(&[whole])[5], Some(35));
        let parts = [segment(0, 2, 7, &[]), segment(2, 2, 7, &[])];
        let index = Index::new(parts.iter());
        assert_eq!((index.size(), index.count()), (Some(7), Some(4)));
        assert_eq!((index.offset(3), index.offset(4)), (Some(21), Some(28)));
        assert_eq!((index.unit_at(27), index.unit_at(28)), (Some(3), None));
    }

    #[test]
    fn end_of_the_last_unit() {
        let list = [(0, 0), (0, 10), (0, 30)];
        assert_eq!(
            offsets(&[segment(0, 2, 0, &list)])[..4],
            [Some(0), Some(10), Some(30), None]
        );
        // One for each field.
        let list = [(0, 0), (0, 5), (0, 10), (0, 20), (0, 30)];
        assert_eq!(
            offsets(&[segment(0, 2, 0, &list)])[..3],
            [Some(0), Some(10), Some(30)]
        );
    }

    #[test]
    fn order_of_pictures() {
        // I B B P in the file is shown as B B I P after one that is missing.
        let index = |shifts: &[i8]| {
            let entries: Vec<_> = shifts.iter().map(|&shift| (shift, 0)).collect();
            Index::new([segment(0, 0, 0, &entries)].iter())
        };
        let order = index(&[1, 1, -2, 0]).order().unwrap();
        assert_eq!(order.shown, [2, 0, 1, 3].map(Some));
        assert_eq!(order.delay, 1);
        assert!(index(&[0, 0, 0]).order().is_none());
        assert!(index(&[1, 0, 0]).order().is_none());
    }
}
