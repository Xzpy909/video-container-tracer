//! Finding the packets of a transport stream in a file.

use std::io::{Read, Seek};

use crate::source::Source;
use crate::{Error, Format, Result};

/// Size of a packet, without what some files put before or after it.
pub(crate) const PACKET: usize = 188;
const SYNC: u8 = 0x47;

/// How far into the file the first packet may be.
const SEARCH: usize = 64 << 10;

/// How many packets in a row show that there are packets at all.
const ENOUGH: usize = 8;

/// How the packets are arranged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Layout {
    /// Distance from one packet to the next.
    pub stride: usize,
    /// Where the first packet starts.
    pub first: u64,
}

/// How many packets there are in a row, up to `ENOUGH`, and whether that is only
/// because the data ends.
fn row(data: &[u8], at: usize, stride: usize) -> (usize, bool) {
    let mut count = 0;
    while count < ENOUGH {
        match data.get(at + count * stride) {
            Some(&SYNC) => count += 1,
            Some(_) => return (count, false),
            None => return (count, true),
        }
    }
    (count, false)
}

impl Layout {
    pub fn detect(start: &[u8]) -> Option<Layout> {
        // The others have a checksum after each packet, of DVB and ATSC.
        const STRIDES: [usize; 4] = [188, 192, 204, 208];
        for at in 0..start.len().min(SEARCH) {
            if start[at] != SYNC {
                continue;
            }
            for stride in STRIDES {
                let (count, is_end) = row(start, at, stride);
                // In a small file it has to be where it belongs.
                let is_first = at == if stride == 192 { 4 } else { 0 };
                if count == ENOUGH || (is_end && is_first && count >= 2) {
                    let first = at as u64;
                    return Some(Layout { stride, first });
                }
            }
        }
        None
    }

    /// Finds the packets of an open file.
    pub fn find<R: Read + Seek>(source: &mut Source<R>) -> Result<Layout> {
        let mut start = vec![0; SEARCH + ENOUGH * 208];
        let count = source.read_at(0, &mut start)?;
        start.truncate(count);
        if let Some(layout) = Layout::detect(&start) {
            return Ok(layout);
        }
        // Encryption of Blu-ray discs leaves the first 16 of each 6144 bytes.
        let is_encrypted = |unit: usize| start.get(unit * 6144 + 4) == Some(&SYNC);
        if (0..ENOUGH).all(is_encrypted) {
            return Err(Error::Unsupported("encrypted Blu-ray disc"));
        }
        Err(Error::UnknownFormat)
    }

    pub fn format(&self) -> Format {
        match self.stride {
            192 => Format::M2ts,
            _ => Format::MpegTs,
        }
    }

    /// Where a packet starts for someone who looks at the file, with the time
    /// before it.
    pub fn offset(&self, position: u64) -> u64 {
        match self.stride {
            192 => position.saturating_sub(4),
            _ => position,
        }
    }

    /// The opposite of `offset`.
    pub fn position(&self, offset: u64) -> u64 {
        match self.stride {
            192 => offset + 4,
            _ => offset,
        }
    }

    /// The first position from `position` on where there should be a packet.
    pub fn align(&self, position: u64) -> u64 {
        let distance = position.saturating_sub(self.first);
        self.first + distance.next_multiple_of(self.stride as u64)
    }

    /// Reads the packet at a position, or the next one after damage, and moves
    /// the position to its start. Returns `false` at the end.
    pub fn read<R: Read + Seek>(
        &self,
        source: &mut Source<R>,
        position: &mut u64,
        packet: &mut [u8; PACKET],
    ) -> Result<bool> {
        if source.read_at(*position, packet)? < PACKET {
            return Ok(false);
        }
        if packet[0] == SYNC {
            return Ok(true);
        }
        let mut data = vec![0; SEARCH];
        loop {
            let count = source.read_at(*position, &mut data)?;
            let part = &data[..count];
            // One at the end of the file is good enough.
            let is_packet = |&at: &usize| {
                let (count, is_end) = row(part, at, self.stride);
                count >= 3 || (is_end && count > 0)
            };
            // What is close to the end of the part is looked at again.
            let is_last = count < data.len();
            let end = if is_last {
                count
            } else {
                count - 3 * self.stride
            };
            // Usually only this packet is damaged.
            let next = Some(self.stride).filter(|&at| at < end).filter(is_packet);
            if let Some(at) = next.or_else(|| (0..end).find(is_packet)) {
                *position += at as u64;
                return Ok(source.read_at(*position, packet)? == PACKET);
            }
            if is_last {
                return Ok(false);
            }
            *position += end as u64;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// Packets with their number in the second byte.
    fn packets(count: u8, stride: usize, before: usize) -> Vec<u8> {
        let mut data = vec![0; count as usize * stride];
        for (number, packet) in data.chunks_mut(stride).enumerate() {
            packet[before] = SYNC;
            packet[before + 1] = number as u8;
        }
        data
    }

    fn numbers(data: Vec<u8>) -> Vec<u8> {
        let mut source = Source::new(Cursor::new(data)).unwrap();
        let layout = Layout::find(&mut source).unwrap();
        let mut position = layout.first;
        let mut packet = [0; PACKET];
        let mut numbers = Vec::new();
        while layout
            .read(&mut source, &mut position, &mut packet)
            .unwrap()
        {
            numbers.push(packet[1]);
            position += layout.stride as u64;
        }
        numbers
    }

    #[test]
    fn all_layouts() {
        for (stride, before) in [(188, 0), (192, 4), (204, 0), (208, 0)] {
            for count in [2, 3, 8, 50] {
                let data = packets(count, stride, before);
                assert_eq!(numbers(data), (0..count).collect::<Vec<_>>());
            }
            // Something before the first packet, and half a packet at the end.
            let mut data = vec![1; 1000];
            data.extend(packets(50, stride, before));
            data.truncate(data.len() - 100);
            assert_eq!(numbers(data), (0..49).collect::<Vec<_>>());
        }
        assert_eq!(Layout::detect(&[SYNC; 100]), None);
        assert_eq!(Layout::detect(b""), None);
    }

    #[test]
    fn damage() {
        let mut data = packets(50, 188, 0);
        data[20 * 188] = 0;
        let mut expected: Vec<u8> = (0..50).filter(|&n| n != 20).collect();
        assert_eq!(numbers(data.clone()), expected);
        data.drain(30 * 188 + 50..30 * 188 + 77);
        expected.retain(|&n| n != 31);
        // The packet with the hole is read together with a part of the next.
        assert_eq!(numbers(data), expected);
    }

    #[test]
    fn encrypted_disc() {
        let mut data = vec![0xaa; 100_000];
        (0..16).for_each(|unit| data[unit * 6144 + 4] = SYNC);
        let mut source = Source::new(Cursor::new(data)).unwrap();
        let error = Layout::find(&mut source).unwrap_err();
        assert!(matches!(error, Error::Unsupported(_)));
    }
}
