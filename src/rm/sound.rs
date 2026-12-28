//! Puts frames of sound back in order.

use super::header::{Layout, Order, u16_at};

/// Which parts of the packets that belong together are exchanged for `sipr`, if they
/// are divided into 96 parts.
const EXCHANGED: [(usize, usize); 38] = [
    (0, 63),
    (1, 22),
    (2, 44),
    (3, 90),
    (5, 81),
    (7, 31),
    (8, 86),
    (9, 58),
    (10, 36),
    (12, 68),
    (13, 39),
    (14, 73),
    (15, 53),
    (16, 69),
    (17, 57),
    (19, 88),
    (20, 34),
    (21, 71),
    (24, 46),
    (25, 94),
    (26, 54),
    (28, 75),
    (29, 50),
    (32, 70),
    (33, 92),
    (35, 74),
    (38, 85),
    (40, 56),
    (42, 87),
    (43, 65),
    (45, 59),
    (48, 79),
    (49, 93),
    (51, 89),
    (55, 95),
    (61, 76),
    (67, 83),
    (77, 80),
];

/// Packets with sound that belong together.
pub(super) struct Group {
    layout: Layout,
    rows: Vec<Vec<u8>>,
    pub start: Option<Start>,
    /// Whether the file tells where a group starts.
    has_starts: bool,
}

/// Where the first packet of a group is, and its time in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Start {
    pub offset: u64,
    pub time: i64,
}

/// The frames of a group with their numbers.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Frames {
    pub start: Start,
    pub is_damaged: bool,
    pub frames: Vec<(usize, Vec<u8>)>,
}

impl Group {
    pub fn new(layout: Layout) -> Group {
        Group {
            layout,
            rows: Vec::new(),
            start: None,
            has_starts: false,
        }
    }

    pub fn reset(&mut self) {
        self.rows.clear();
        self.start = None;
    }

    /// Adds a packet, and takes the group if it is complete.
    pub fn push(&mut self, data: &[u8], start: Start, is_first: bool, found: &mut Vec<Frames>) {
        if is_first {
            self.has_starts = true;
            if !self.rows.is_empty() {
                self.end(true, found);
            }
        }
        if self.rows.is_empty() {
            // This is in the middle of a group.
            if !is_first && self.has_starts {
                return;
            }
            self.start = Some(start);
        }
        self.rows.push(data.to_vec());
        if self.rows.len() >= self.layout.rows {
            self.end(false, found);
        }
    }

    /// Takes what is there of a group. If packets are missing in the middle, the
    /// order of the others is not known for sure.
    pub fn end(&mut self, is_damaged: bool, found: &mut Vec<Frames>) {
        let rows = std::mem::take(&mut self.rows);
        let Some(start) = self.start.take() else {
            return;
        };
        let frames = frames(&self.layout, rows);
        if !frames.is_empty() {
            found.push(Frames {
                start,
                is_damaged,
                frames,
            });
        }
    }
}

fn frames(layout: &Layout, mut rows: Vec<Vec<u8>>) -> Vec<(usize, Vec<u8>)> {
    let Layout {
        order,
        rows: count,
        row: size,
        frame,
        ..
    } = *layout;
    if order == Order::Sizes {
        let rows = rows.iter().filter_map(|row| with_sizes(row));
        return rows.flatten().enumerate().collect();
    }
    if frame == 0 {
        let rows = rows.into_iter().filter(|row| !row.is_empty());
        return rows.enumerate().collect();
    }
    if order == Order::Sipr {
        // Parts of each frame are everywhere.
        if rows.len() < count || rows.iter().any(|row| row.len() < size) {
            return Vec::new();
        }
        rows.iter_mut().for_each(|row| row.truncate(size));
        let mut data = rows.concat();
        exchange(&mut data);
        let frames = data.chunks_exact(frame).map(<[u8]>::to_vec);
        return frames.enumerate().collect();
    }
    let place = |row: usize, frame: usize| match order {
        Order::Columns => frame * count + row,
        // First the packets with even numbers, then the others.
        Order::Generic => frame * count + count.div_ceil(2) * (row % 2) + row / 2,
        _ => frame,
    };
    let mut found = Vec::new();
    for (row, data) in rows.iter().enumerate() {
        // Without groups, the size is only the usual one.
        let data = match order {
            Order::Plain => &data[..],
            _ => &data[..data.len().min(size)],
        };
        let frames = data.chunks_exact(frame).enumerate();
        found.extend(frames.map(|(index, data)| (place(row, index), data.to_vec())));
    }
    found.sort_unstable_by_key(|(place, _)| *place);
    found
}

/// Divides a packet that starts with the number of frames and their sizes.
fn with_sizes(data: &[u8]) -> Option<Vec<Vec<u8>>> {
    let count = usize::from(u16_at(data, 0)? >> 4 & 15);
    let mut rest = data.get(2 + 2 * count..)?;
    let mut frames = Vec::new();
    for index in 0..count {
        let size = u16_at(data, 2 + 2 * index)?;
        let Some((frame, after)) = rest.split_at_checked(size.into()) else {
            break;
        };
        if !frame.is_empty() {
            frames.push(frame.to_vec());
        }
        rest = after;
    }
    Some(frames)
}

/// Puts the parts back that were exchanged for `sipr`. They consist of units of 4
/// bits, of which the lower one in a byte comes first.
fn exchange(data: &mut [u8]) {
    let size = data.len() * 2 / 96;
    let get = |data: &[u8], at: usize| data[at / 2] >> (at % 2 * 4) & 15;
    let set = |data: &mut [u8], at: usize, value: u8| {
        let shift = at % 2 * 4;
        data[at / 2] = data[at / 2] & !(15 << shift) | value << shift;
    };
    for (one, other) in EXCHANGED {
        for index in 0..size {
            let (one, other) = (one * size + index, other * size + index);
            let (first, second) = (get(data, one), get(data, other));
            set(data, one, second);
            set(data, other, first);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(order: Order, rows: usize, row: usize) -> Layout {
        Layout {
            order,
            rows,
            row,
            frame: 1,
            samples: 1,
        }
    }

    fn numbers(order: Order, rows: &[&[u8]], row: usize, count: usize) -> Vec<(usize, u8)> {
        let rows = rows.iter().map(|row| row.to_vec()).collect();
        let frames = frames(&layout(order, count, row), rows);
        frames
            .into_iter()
            .map(|(at, frame)| (at, frame[0]))
            .collect()
    }

    #[test]
    fn orders() {
        // The contents are the places where they belong.
        let rows: [&[u8]; 3] = [&[0, 3], &[2, 5], &[1, 4]];
        let all: Vec<_> = (0..6).map(|n| (n, n as u8)).collect();
        assert_eq!(numbers(Order::Generic, &rows, 2, 3), all);
        // Without the last packet.
        let expected = [(0, 0), (2, 2), (3, 3), (5, 5)];
        assert_eq!(numbers(Order::Generic, &rows[..2], 2, 3), expected);

        let rows: [&[u8]; 4] = [&[0, 4], &[1, 5], &[2, 6], &[3, 7]];
        let all: Vec<_> = (0..8).map(|n| (n, n as u8)).collect();
        assert_eq!(numbers(Order::Columns, &rows, 2, 4), all);
    }

    #[test]
    fn exchanged_parts() {
        let mut data: Vec<u8> = (0..48).collect();
        exchange(&mut data);
        // The first byte has the upper half of byte 31, and the lower one of byte 11.
        assert_eq!(data[0], 0xb1);
        exchange(&mut data);
        assert_eq!(data, (0..48).collect::<Vec<u8>>());
    }

    #[test]
    fn frames_with_sizes() {
        let data = [0, 0x20, 0, 1, 0, 2, 7, 8, 9];
        assert_eq!(with_sizes(&data).unwrap(), [vec![7], vec![8, 9]]);
        assert_eq!(with_sizes(&data[..8]).unwrap(), [vec![7]]);
        assert_eq!(with_sizes(&[0, 0x20, 0]), None);
    }

    #[test]
    fn groups_that_are_cut() {
        let mut group = Group::new(layout(Order::Columns, 2, 1));
        let mut found = Vec::new();
        let start = |offset| Start { offset, time: 0 };
        group.push(&[1], start(1), true, &mut found);
        group.push(&[2], start(2), true, &mut found);
        group.push(&[3], start(3), false, &mut found);
        // This is not the start of a group.
        group.push(&[4], start(4), false, &mut found);
        let found: Vec<_> = found
            .iter()
            .map(|group| (group.start.offset, group.is_damaged, group.frames.len()))
            .collect();
        assert_eq!(found, [(1, true, 1), (2, false, 2)]);
    }
}
