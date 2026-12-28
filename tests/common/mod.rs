//! Writes transport streams for tests, and reads files.

#![allow(dead_code)]

use std::io::Cursor;

use video_container_tracer::{Packet, Reader};

pub type File = Reader<Cursor<Vec<u8>>>;

pub fn open(data: Vec<u8>) -> File {
    Reader::open(Cursor::new(data)).unwrap()
}

pub fn packets(reader: &mut File) -> Vec<Packet> {
    std::iter::from_fn(|| reader.next_packet().unwrap()).collect()
}

/// The CRC-32 of zlib.
pub fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            crc >> 1 ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// The CRC-32 of MPEG, for tables.
fn crc32_of_table(data: &[u8]) -> u32 {
    data.iter().fold(!0, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte) << 24, |crc, _| {
            crc << 1 ^ (0x04c1_1db7 & (crc >> 31).wrapping_neg())
        })
    })
}

/// A section of a table, as the contents of a packet.
fn section(id: u8, number: u16, contents: &[u8]) -> Vec<u8> {
    let size = (contents.len() + 9) as u16 | 0xb000;
    let mut out = vec![id];
    out.extend(size.to_be_bytes());
    out.extend(number.to_be_bytes());
    out.extend([0xc1, 0, 0]);
    out.extend(contents);
    out.extend(crc32_of_table(&out).to_be_bytes());
    out.insert(0, 0);
    out
}

/// A PAT for programs and the PIDs of their maps.
pub fn pat(programs: &[(u16, u16)]) -> Vec<u8> {
    let entries = programs.iter().map(|(number, pid)| {
        let (number, pid) = (number.to_be_bytes(), (pid | 0xe000).to_be_bytes());
        [number, pid].concat()
    });
    section(0, 1, &entries.collect::<Vec<_>>().concat())
}

/// A PMT with the stream type, PID and descriptors of each track.
pub fn pmt(number: u16, tracks: &[(u8, u16, &[u8])]) -> Vec<u8> {
    let mut contents = vec![0xff, 0xff, 0xf0, 0];
    for (kind, pid, descriptors) in tracks {
        contents.push(*kind);
        contents.extend((pid | 0xe000).to_be_bytes());
        contents.extend((descriptors.len() as u16 | 0xf000).to_be_bytes());
        contents.extend(*descriptors);
    }
    section(2, number, &contents)
}

fn timestamp(start: u8, time: u64) -> [u8; 5] {
    [
        start << 4 | (time >> 29) as u8 & 0xe | 1,
        (time >> 22) as u8,
        (time >> 14) as u8 | 1,
        (time >> 7) as u8,
        (time << 1) as u8 | 1,
    ]
}

/// A PES packet, with a time in units of 1/90000 seconds.
pub fn pes(time: Option<u64>, data: &[u8]) -> Vec<u8> {
    let time = time.map(|time| timestamp(2, time));
    let time = time.as_ref().map_or(&[][..], |time| &time[..]);
    let size = (3 + time.len() + data.len()) as u16;
    let mut out = vec![0, 0, 1, 0xbd];
    out.extend(size.to_be_bytes());
    out.extend([
        0x80,
        if time.is_empty() { 0 } else { 0x80 },
        time.len() as u8,
    ]);
    out.extend(time);
    out.extend(data);
    out
}

/// A PES packet with `stream_id_extension`.
pub fn pes_with_extension(time: u64, extension: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0, 0, 1, 0xfd];
    out.extend((3 + 8 + data.len() as u16).to_be_bytes());
    out.extend([0x80, 0x81, 8]);
    out.extend(timestamp(2, time));
    out.extend([0x0f, 0x81, extension]);
    out.extend(data);
    out
}

/// A transport stream that is being written.
#[derive(Default)]
pub struct Stream {
    pub data: Vec<u8>,
    counters: std::collections::HashMap<u16, u8>,
}

impl Stream {
    pub fn new(tracks: &[(u8, u16, &[u8])]) -> Stream {
        let mut stream = Stream::default();
        stream.add(0, &pat(&[(1, 0x100)]));
        stream.add(0x100, &pmt(1, tracks));
        stream
    }

    /// Divides something into packets.
    pub fn add(&mut self, pid: u16, contents: &[u8]) {
        let mut is_start = true;
        for part in contents.chunks(184) {
            let counter = self.counters.entry(pid).or_default();
            let start = if is_start { 0x4000 } else { 0 };
            let [high, low] = (pid | start).to_be_bytes();
            self.data.extend([0x47, high, low]);
            let missing = 184 - part.len();
            let has_filler = u8::from(missing > 0);
            self.data.push((has_filler << 5) | 0x10 | *counter);
            if missing > 0 {
                let mut filler = vec![0xff; missing];
                filler[0] = missing as u8 - 1;
                if missing > 1 {
                    filler[1] = 0;
                }
                self.data.extend(filler);
            }
            self.data.extend(part);
            *counter = (*counter + 1) & 15;
            is_start = false;
        }
    }

    pub fn open(&self) -> File {
        open(self.data.clone())
    }
}

/// A program stream that is being written.
#[derive(Default)]
pub struct ProgramStream {
    pub data: Vec<u8>,
    is_mpeg_1: bool,
}

impl ProgramStream {
    pub fn mpeg_1() -> ProgramStream {
        ProgramStream {
            is_mpeg_1: true,
            ..ProgramStream::default()
        }
    }

    /// A pack header, with a time in units of 1/90000 seconds.
    pub fn pack(&mut self, time: u64) {
        self.data.extend([0, 0, 1, 0xba]);
        if self.is_mpeg_1 {
            self.data.extend(timestamp(2, time));
            self.data.extend([0x80, 0x1b, 0x91]);
            return;
        }
        let part = |shift: u32, mask: u64| (time >> shift & mask) as u8;
        self.data.extend([
            0x44 | part(27, 0x38) | part(28, 3),
            part(20, 0xff),
            part(12, 0xf8) | 4 | part(13, 3),
            part(5, 0xff),
            part(0, 0x1f) << 3 | 4,
            1,
            1,
            0x89,
            0xc3,
            0xf8,
        ]);
    }

    /// A packet, with a time in units of 1/90000 seconds.
    pub fn packet(&mut self, id: u8, time: Option<u64>, data: &[u8]) {
        if !self.is_mpeg_1 {
            let mut packet = pes(time, data);
            packet[3] = id;
            self.data.extend(packet);
            return;
        }
        let mut contents = vec![0xff; data.len() % 5];
        contents.extend([0x60, 0x20]);
        match time {
            Some(time) => contents.extend(timestamp(2, time)),
            None => contents.push(15),
        }
        contents.extend(data);
        self.data.extend([0, 0, 1, id]);
        self.data.extend((contents.len() as u16).to_be_bytes());
        self.data.extend(contents);
    }
}

/// A frame of MP2 with 32 kbit/s, which lasts 24 ms.
pub fn mp2(content: u8) -> Vec<u8> {
    let mut frame = vec![content; 96];
    frame[..4].copy_from_slice(&[0xff, 0xfd, 0x14, 0xc0]);
    frame
}
