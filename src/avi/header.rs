//! The list of headers at the start of the file.

use crate::windows::{text, u16_at, u32_at};

/// What comes after the identifier and the size of a chunk is padded to an even
/// size.
pub(super) struct Chunks<'a>(pub &'a [u8]);

impl<'a> Iterator for Chunks<'a> {
    type Item = ([u8; 4], &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let id = self.0.get(..4)?.try_into().ok()?;
        let size = u32_at(self.0, 4)? as usize;
        let rest = &self.0[8..];
        // One that is cut off can still have the important parts.
        let data = &rest[..size.min(rest.len())];
        self.0 = rest.get(size.saturating_add(size % 2)..).unwrap_or(&[]);
        Some((id, data))
    }
}

/// What the headers say about a stream.
#[derive(Debug, Default)]
pub(super) struct Stream {
    /// Such as `vids` or `auds`.
    pub kind: [u8; 4],
    pub handler: [u8; 4],
    pub scale: u32,
    pub rate: u32,
    pub start: u32,
    pub length: u32,
    pub sample_size: u32,
    /// `BITMAPINFO` or `WAVEFORMATEX`.
    pub format: Vec<u8>,
    pub name: Option<String>,
    /// The index of OpenDML, or a list of its parts.
    pub index: Vec<u8>,
    /// The aspect ratio of the whole picture.
    pub aspect: Option<(u32, u32)>,
}

#[derive(Debug, Default)]
pub(super) struct Headers {
    /// How long a picture is shown, in microseconds.
    pub picture_time: u32,
    pub streams: Vec<Stream>,
}

/// Reads the contents of `hdrl`.
pub(super) fn parse(data: &[u8]) -> Headers {
    /// Streams are numbered with two digits.
    const MAX_STREAMS: usize = 100;
    let mut headers = Headers::default();
    for (id, data) in Chunks(data) {
        match &id {
            b"avih" => headers.picture_time = u32_at(data, 0).unwrap_or(0),
            b"LIST" if data.starts_with(b"strl") && headers.streams.len() < MAX_STREAMS => {
                headers.streams.push(stream(&data[4..]));
            }
            _ => {}
        }
    }
    headers
}

fn stream(data: &[u8]) -> Stream {
    let mut stream = Stream::default();
    for (id, data) in Chunks(data) {
        let number = |at| u32_at(data, at).unwrap_or(0);
        let letters = |at| number(at).to_le_bytes();
        match &id {
            b"strh" => {
                stream.kind = letters(0);
                stream.handler = letters(4);
                stream.scale = number(20);
                stream.rate = number(24);
                stream.start = number(28);
                stream.length = number(32);
                stream.sample_size = number(44);
            }
            b"strf" => stream.format = data.to_vec(),
            b"strn" => stream.name = text(data),
            b"indx" => stream.index = data.to_vec(),
            b"vprp" => {
                let aspect = u16_at(data, 22).zip(u16_at(data, 20));
                let aspect = aspect.map(|(x, y)| (x.into(), y.into()));
                stream.aspect = aspect.filter(|&(x, y)| x > 0 && y > 0);
            }
            _ => {}
        }
    }
    stream
}
