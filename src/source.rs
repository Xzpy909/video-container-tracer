//! Reading at any position of a file.

use std::io::{BufReader, ErrorKind, Read, Seek, SeekFrom};

use crate::Result;

/// How much to read at once.
const BUFFER: usize = 64 << 10;

pub(crate) struct Source<R> {
    reader: BufReader<R>,
    /// Where the reader is, or `None` after a failure.
    position: Option<u64>,
    length: u64,
    /// Where the part of the file starts that this reads.
    start: u64,
}

impl<R: Read + Seek> Source<R> {
    pub fn new(reader: R) -> Result<Source<R>> {
        let mut reader = BufReader::with_capacity(BUFFER, reader);
        let length = reader.seek(SeekFrom::End(0))?;
        Ok(Source {
            reader,
            position: Some(length),
            length,
            start: 0,
        })
    }

    /// Leaves out the start of the file. Positions count from there.
    pub fn skip(&mut self, count: u64) {
        self.start += count;
        self.length = self.length.saturating_sub(count);
    }

    pub fn length(&self) -> u64 {
        self.length
    }

    /// Reads as much as fits into `data`, or less at the end of the file.
    /// Returns how much.
    pub fn read_at(&mut self, position: u64, data: &mut [u8]) -> Result<usize> {
        let position = position.saturating_add(self.start);
        // Keeps what is in the buffer where possible.
        let difference = |from: u64| i64::try_from(i128::from(position) - i128::from(from)).ok();
        let distance = self.position.and_then(difference);
        self.position = None;
        match distance {
            Some(distance) => self.reader.seek_relative(distance)?,
            None => {
                self.reader.seek(SeekFrom::Start(position))?;
            }
        }
        let mut count = 0;
        while count < data.len() {
            match self.reader.read(&mut data[count..]) {
                Ok(0) => break,
                Ok(read) => count += read,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
        self.position = Some(position + count as u64);
        Ok(count)
    }
}
