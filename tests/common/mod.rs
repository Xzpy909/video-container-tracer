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

/// A chunk of AVI, padded to an even size.
pub fn chunk(id: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    out.resize(out.len().next_multiple_of(2), 0);
    out
}

fn list(id: &[u8; 4], kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    chunk(id, &[kind, data].concat())
}

/// Which index an AVI file gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AviIndex {
    None,
    /// `idx1` with places from `movi` on.
    Old,
    /// `idx1` with places from the start of the file on.
    OldAbsolute,
    /// OpenDML, with several parts of the file.
    OpenDml,
}

/// An AVI file that is being written.
#[derive(Default)]
pub struct Avi {
    /// The contents of `strl`, without the index.
    streams: Vec<Vec<u8>>,
    /// Identifier, contents, and whether it is a key.
    chunks: Vec<([u8; 4], Vec<u8>, bool)>,
}

impl Avi {
    /// Adds a stream whose units last `scale / rate` seconds.
    pub fn stream(&mut self, kind: &[u8; 4], time: [u32; 2], size: u32, format: &[u8]) {
        let mut header = kind.to_vec();
        header.extend([0; 16]);
        header.extend(time.iter().flat_map(|number| number.to_le_bytes()));
        header.extend([0; 4]);
        header.extend(1u32.to_le_bytes());
        header.extend([0; 8]);
        header.extend(size.to_le_bytes());
        header.extend([0; 8]);
        let data = [chunk(b"strh", &header), chunk(b"strf", format)].concat();
        self.streams.push(data);
    }

    /// 25 pictures per second.
    pub fn video(&mut self, fourcc: &[u8; 4], extra: &[u8]) {
        let mut format = 40u32.to_le_bytes().to_vec();
        format.extend(64u32.to_le_bytes());
        format.extend(48u32.to_le_bytes());
        format.extend([1, 0, 24, 0]);
        format.extend(fourcc);
        format.extend([0; 20]);
        format.extend(extra);
        self.stream(b"vids", [1, 25], 0, &format);
    }

    /// 8000 samples per second with 16 bits.
    pub fn pcm(&mut self) {
        let format = [1, 0, 1, 0, 0x40, 0x1f, 0, 0, 0x80, 0x3e, 0, 0, 2, 0, 16, 0];
        self.stream(b"auds", [1, 8000], 2, &format);
    }

    /// Adds something to the headers of the last stream.
    pub fn header(&mut self, id: &[u8; 4], data: &[u8]) {
        self.streams.last_mut().unwrap().extend(chunk(id, data));
    }

    pub fn add(&mut self, id: &[u8; 4], data: &[u8], is_key: bool) {
        self.chunks.push((*id, data.to_vec(), is_key));
    }

    pub fn write(&self, index: AviIndex) -> Vec<u8> {
        let is_large = index == AviIndex::OpenDml;
        let size = if is_large {
            self.chunks.len().div_ceil(3)
        } else {
            self.chunks.len()
        };
        let mut parts: Vec<_> = self.chunks.chunks(size.max(1)).collect();
        if parts.is_empty() {
            parts.push(&[]);
        }
        // Where the parts of the index are is not known at first.
        let mut places = vec![vec![0u64; parts.len()]; self.streams.len()];
        loop {
            let mut found = places.clone();
            let mut headers = chunk(b"avih", &[0; 56]);
            for (number, stream) in self.streams.iter().enumerate() {
                let mut data = stream.clone();
                if is_large {
                    let mut super_index = vec![4, 0, 0, 0];
                    super_index.extend((parts.len() as u32).to_le_bytes());
                    super_index.extend([0; 16]);
                    for place in &places[number] {
                        super_index.extend(place.to_le_bytes());
                        super_index.extend([0; 8]);
                    }
                    data.extend(chunk(b"indx", &super_index));
                }
                headers.extend(list(b"LIST", b"strl", &data));
            }
            let mut out = Vec::new();
            for (number, part) in parts.iter().enumerate() {
                let start = out.len() + 12;
                let headers = match number {
                    0 => list(b"LIST", b"hdrl", &headers),
                    _ => Vec::new(),
                };
                let base = start + headers.len() + 8;
                let mut movi = Vec::new();
                let mut old = Vec::new();
                let mut new = vec![Vec::new(); self.streams.len()];
                for (id, data, is_key) in *part {
                    let at = movi.len() + 4;
                    let stream = usize::from(id[1] - b'0');
                    let size = data.len() as u32;
                    old.extend(id);
                    old.extend((u32::from(*is_key) << 4).to_le_bytes());
                    let absolute = index == AviIndex::OldAbsolute;
                    let place = if absolute { base + at } else { at };
                    old.extend((place as u32).to_le_bytes());
                    old.extend(size.to_le_bytes());
                    new[stream].extend((at as u32 + 8).to_le_bytes());
                    new[stream].extend((size | u32::from(!is_key) << 31).to_le_bytes());
                    movi.extend(chunk(id, data));
                }
                if is_large {
                    for (stream, entries) in new.iter().enumerate() {
                        found[stream][number] = (base + 4 + movi.len()) as u64;
                        let mut data = vec![2, 0, 0, 1];
                        data.extend((entries.len() as u32 / 8).to_le_bytes());
                        data.extend([0; 4]);
                        data.extend((base as u64).to_le_bytes());
                        data.extend([0; 4]);
                        data.extend(entries);
                        movi.extend(chunk(&[b'i', b'x', b'0', b'0' + stream as u8], &data));
                    }
                }
                let mut data = [headers, list(b"LIST", b"movi", &movi)].concat();
                if matches!(index, AviIndex::Old | AviIndex::OldAbsolute) {
                    data.extend(chunk(b"idx1", &old));
                }
                let kind = if number == 0 { b"AVI " } else { b"AVIX" };
                out.extend(list(b"RIFF", kind, &data));
            }
            if found == places {
                return out;
            }
            places = found;
        }
    }
}

/// An FLV file that is being written.
pub struct Flv {
    pub data: Vec<u8>,
}

impl Default for Flv {
    fn default() -> Flv {
        let data = b"FLV\x01\x05\0\0\0\x09\0\0\0\0".to_vec();
        Flv { data }
    }
}

impl Flv {
    /// Adds a tag with a time in milliseconds.
    pub fn tag(&mut self, kind: u8, time: i32, data: &[u8]) {
        let size = data.len() as u32;
        self.data.push(kind);
        self.data.extend(&size.to_be_bytes()[1..]);
        let [high, rest @ ..] = time.to_be_bytes();
        self.data.extend(rest);
        self.data.extend([high, 0, 0, 0]);
        self.data.extend(data);
        self.data.extend((size + 11).to_be_bytes());
    }
}

/// Puts the sizes back that start codes have replaced.
pub fn with_sizes(data: &[u8]) -> Vec<u8> {
    let is_start = |at: &usize| data[*at..].starts_with(&[0, 0, 0, 1]);
    let starts: Vec<usize> = (0..data.len()).filter(is_start).collect();
    let mut out = data.to_vec();
    for (index, &start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(data.len());
        out[start..start + 4].copy_from_slice(&((end - start - 4) as u32).to_be_bytes());
    }
    out
}

/// An ASF file that is being written. All data packets have 200 bytes.
#[derive(Default)]
pub struct Asf {
    /// The objects of the header, and of its extension.
    pub header: Vec<u8>,
    pub extension: Vec<u8>,
    /// The data packets.
    pub data: Vec<u8>,
    /// The time of each step and the numbers of data packets.
    pub index: Option<(u64, Vec<u32>)>,
    /// Whether it was recorded while it was sent.
    pub is_broadcast: bool,
}

/// The number of the stream with 128 for a key, the number and the size of the
/// object, where the payload starts in it, its time, and the contents.
pub type AsfPayload<'a> = (u8, u8, usize, usize, u32, &'a [u8]);

/// An identifier as people write it.
pub fn guid(text: &str) -> Vec<u8> {
    let digits: String = text.chars().filter(|&letter| letter != '-').collect();
    let byte = |at: usize| u8::from_str_radix(&digits[2 * at..2 * at + 2], 16).unwrap();
    let order = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    order.into_iter().map(byte).collect()
}

pub fn asf_object(kind: &str, contents: &[u8]) -> Vec<u8> {
    let size = (contents.len() as u64 + 24).to_le_bytes();
    [&guid(kind)[..], &size, contents].concat()
}

/// Text in UTF-16, with a zero at the end.
pub fn utf16(text: &str) -> Vec<u8> {
    let units = text.encode_utf16().chain([0]);
    units.flat_map(u16::to_le_bytes).collect()
}

impl Asf {
    pub const PACKET: usize = 200;
    /// How much later the times in the file are, in milliseconds.
    pub const PREROLL: u32 = 3000;

    /// The properties of a stream. `correction` is for sound that is mixed up.
    pub fn properties(kind: &str, number: u16, format: &[u8], correction: &[u8]) -> Vec<u8> {
        let mut data = guid(kind);
        data.extend(match correction {
            [] => guid("20FB5700-5B55-11CF-A8FD-00805F5C442B"),
            _ => guid("BFC3CD50-618F-11CF-8BB2-00AA00B4E220"),
        });
        data.extend([0; 8]);
        data.extend((format.len() as u32).to_le_bytes());
        data.extend((correction.len() as u32).to_le_bytes());
        data.extend(number.to_le_bytes());
        data.extend([0; 4]);
        data.extend(format);
        data.extend(correction);
        asf_object("B7DC0791-A9B7-11CF-8EE6-00C00C205365", &data)
    }

    /// Adds a stream with video of 64x48 pixels.
    pub fn video(&mut self, number: u16, fourcc: &[u8; 4], extra: &[u8]) {
        let size = (40 + extra.len() as u16).to_le_bytes();
        let mut format = [64u32.to_le_bytes(), 48u32.to_le_bytes()].concat();
        format.extend([2, size[0], size[1], size[0], size[1], 0, 0]);
        format.extend(64u32.to_le_bytes());
        format.extend(48u32.to_le_bytes());
        format.extend([1, 0, 24, 0]);
        format.extend(fourcc);
        format.extend([0; 20]);
        format.extend(extra);
        let kind = "BC19EFC0-5B4D-11CF-A8FD-00805F5C442B";
        let properties = Asf::properties(kind, number, &format, &[]);
        self.header.extend(properties);
    }

    /// Adds a stream with sound of 8000 bytes per second.
    pub fn sound(&mut self, number: u16, tag: u16, block: u16, correction: &[u8]) {
        let mut format = tag.to_le_bytes().to_vec();
        format.extend([1, 0, 0x40, 0x1f, 0, 0, 0x40, 0x1f, 0, 0]);
        format.extend(block.to_le_bytes());
        format.extend([8, 0, 0, 0]);
        let kind = "F8699E40-5B4D-11CF-A8FD-00805F5C442B";
        let properties = Asf::properties(kind, number, &format, correction);
        self.header.extend(properties);
    }

    pub fn packet(&mut self, payloads: &[AsfPayload]) {
        let mut data = vec![0x82, 0, 0, 0x11, 0x5d, 0, 0];
        data.extend(payloads.first().map_or(0, |first| first.4).to_le_bytes());
        data.extend([0, 0, 0x80 | payloads.len() as u8]);
        for (stream, object, size, start, time, contents) in payloads {
            data.extend([*stream, *object]);
            data.extend((*start as u32).to_le_bytes());
            data.push(8);
            data.extend((*size as u32).to_le_bytes());
            data.extend((time + Asf::PREROLL).to_le_bytes());
            data.extend((contents.len() as u16).to_le_bytes());
            data.extend(*contents);
        }
        let padding = Asf::PACKET - data.len();
        data[5..7].copy_from_slice(&(padding as u16).to_le_bytes());
        data.resize(Asf::PACKET, 0);
        self.data.extend(data);
    }

    /// Adds an object of a stream, in as many data packets as it needs.
    pub fn add(&mut self, stream: u8, object: u8, time: u32, contents: &[u8]) {
        for (number, part) in contents.chunks(150).enumerate() {
            self.packet(&[(stream, object, contents.len(), number * 150, time, part)]);
        }
    }

    pub fn write(&self, milliseconds: u64) -> Vec<u8> {
        let count = (self.data.len() / Asf::PACKET) as u64;
        let mut properties = vec![0; 32];
        properties.extend(count.to_le_bytes());
        let duration = milliseconds + u64::from(Asf::PREROLL);
        properties.extend((duration * 10_000).to_le_bytes());
        properties.extend([0; 8]);
        properties.extend(u64::from(Asf::PREROLL).to_le_bytes());
        properties.extend([u8::from(self.is_broadcast), 0, 0, 0]);
        properties.extend((Asf::PACKET as u32).to_le_bytes());
        properties.extend((Asf::PACKET as u32).to_le_bytes());
        properties.extend([0; 4]);
        let mut extension = guid("ABD3D211-A9BA-11CF-8EE6-00C00C205365");
        extension.extend([6, 0]);
        extension.extend((self.extension.len() as u32).to_le_bytes());
        extension.extend(&self.extension);
        let objects = [
            asf_object("8CABDCA1-A947-11CF-8EE4-00C00C205365", &properties),
            asf_object("5FBF03B5-A92E-11CF-8EE3-00C00C205365", &extension),
            self.header.clone(),
        ];
        let header = [&[4, 0, 0, 0, 1, 2], &objects.concat()[..]].concat();
        let mut data = vec![0; 16];
        data.extend(count.to_le_bytes());
        data.extend([1, 1]);
        data.extend(&self.data);
        let mut out = asf_object("75B22630-668E-11CF-A6D9-00AA0062CE6C", &header);
        out.extend(asf_object("75B22636-668E-11CF-A6D9-00AA0062CE6C", &data));
        if let Some((step, packets)) = &self.index {
            let mut index = vec![0; 16];
            index.extend((step * 10_000).to_le_bytes());
            index.extend([1, 0, 0, 0]);
            index.extend((packets.len() as u32).to_le_bytes());
            for packet in packets {
                index.extend(packet.to_le_bytes());
                index.extend([1, 0]);
            }
            out.extend(asf_object("33000890-E5B1-11CF-89F4-00A0C90349CB", &index));
        }
        out
    }
}

/// A RealMedia file that is being written.
#[derive(Default)]
pub struct Rm {
    /// The `MDPR` objects.
    headers: Vec<u8>,
    /// The packets of each `DATA` object.
    data: Vec<(u32, Vec<u8>)>,
}

fn rm_object(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
    let size = contents.len() as u32 + 10;
    [&kind[..], &size.to_be_bytes(), &[0, 0], contents].concat()
}

impl Rm {
    /// Describes a stream.
    pub fn stream(&mut self, number: u16, kind: &str, header: &[u8]) {
        let mut data = number.to_be_bytes().to_vec();
        data.extend([0; 28]);
        data.push(9);
        data.extend(b"Moonforge");
        data.push(kind.len() as u8);
        data.extend(kind.as_bytes());
        data.extend((header.len() as u32).to_be_bytes());
        data.extend(header);
        self.headers.extend(rm_object(b"MDPR", &data));
    }

    /// The header of video with 64x48 pixels.
    pub fn video(fourcc: &[u8; 4]) -> Vec<u8> {
        let mut data = 34u32.to_be_bytes().to_vec();
        data.extend(b"VIDO");
        data.extend(fourcc);
        data.extend([0, 64, 0, 48, 0, 12, 0, 0, 0, 0, 0, 25, 0, 0]);
        // The second number is the version of the encoder.
        data.extend([0, 0, 0, 0, 0x20, 0x20, 0, 0]);
        data
    }

    /// The header of sound with 8000 samples per second. The order of the frames
    /// covers `rows` packets with a size of `row`.
    pub fn sound(
        fourcc: &[u8; 4],
        order: &[u8; 4],
        [rows, row, frame]: [u16; 3],
        config: &[u8],
    ) -> Vec<u8> {
        let mut data = b".ra\xfd\0\x05\0\0.ra5".to_vec();
        data.resize(24, 0);
        data.extend(u32::from(frame).to_be_bytes());
        data.resize(40, 0);
        for size in [rows, row, frame] {
            data.extend(size.to_be_bytes());
        }
        data.resize(54, 0);
        data.extend([0x1f, 0x40, 0, 0, 0, 16, 0, 1]);
        data.extend(order);
        data.extend(fourcc);
        data.extend([0; 4]);
        data.extend((config.len() as u32).to_be_bytes());
        data.extend(config);
        let size = data.len() as u32 - 16;
        data[18..22].copy_from_slice(&size.to_be_bytes());
        data
    }

    /// Several headers for one stream, and which one each rule stands for.
    pub fn several(rules: &[u16], headers: &[Vec<u8>]) -> Vec<u8> {
        let mut data = b"MLTI".to_vec();
        data.extend((rules.len() as u16).to_be_bytes());
        data.extend(rules.iter().flat_map(|rule| rule.to_be_bytes()));
        data.extend((headers.len() as u16).to_be_bytes());
        for header in headers {
            data.extend((header.len() as u32).to_be_bytes());
            data.extend(header);
        }
        data
    }

    /// Starts another `DATA` object.
    pub fn part(&mut self) {
        self.data.push((0, Vec::new()));
    }

    fn packet(&mut self, header: &[u8], data: &[u8], version: u8) {
        if self.data.is_empty() {
            self.part();
        }
        let (count, out) = self.data.last_mut().unwrap();
        *count += 1;
        let size = (4 + header.len() + data.len()) as u16;
        out.extend([0, version]);
        out.extend(size.to_be_bytes());
        out.extend(header);
        out.extend(data);
    }

    /// Adds a packet with a time in milliseconds.
    pub fn add(&mut self, stream: u16, time: u32, is_key: bool, data: &[u8]) {
        let mut header = stream.to_be_bytes().to_vec();
        header.extend(time.to_be_bytes());
        header.extend([0, u8::from(is_key) << 1]);
        self.packet(&header, data, 0);
    }

    /// Adds a packet with a rule, as in recordings of streams.
    pub fn add_with_rule(&mut self, stream: u16, time: u32, rule: u16, data: &[u8]) {
        let mut header = stream.to_be_bytes().to_vec();
        header.extend(time.to_be_bytes());
        header.extend(rule.to_be_bytes());
        header.push(0);
        self.packet(&header, data, 1);
    }

    pub fn write(&self) -> Vec<u8> {
        let mut out = b".RMF\0\0\0\x12\0\0\0\0\0\0\0\0\0\0".to_vec();
        let start = out.len() + 50 + self.headers.len();
        let sizes = self.data.iter().map(|(_, data)| data.len() + 18);
        let end = start + sizes.sum::<usize>();
        let mut properties = vec![0; 28];
        properties.extend((end as u32).to_be_bytes());
        properties.extend((start as u32).to_be_bytes());
        properties.extend([0; 4]);
        out.extend(rm_object(b"PROP", &properties));
        out.extend(&self.headers);
        for (number, (count, data)) in self.data.iter().enumerate() {
            let next = out.len() + 18 + data.len();
            let next = if number + 1 < self.data.len() {
                next
            } else {
                0
            };
            let mut contents = count.to_be_bytes().to_vec();
            contents.extend((next as u32).to_be_bytes());
            contents.extend(data);
            out.extend(rm_object(b"DATA", &contents));
        }
        out.extend(rm_object(b"INDX", &[0; 10]));
        out
    }
}

/// An Ogg file that is being written.
#[derive(Default)]
pub struct Ogg {
    pub data: Vec<u8>,
    /// The serial number of each stream, and the number of its next page.
    pages: Vec<(u32, u32)>,
}

impl Ogg {
    /// The page has the start of a stream.
    pub const FIRST: u8 = 2;
    pub const LAST: u8 = 4;
    /// The page starts with the rest of a packet.
    pub const REST: u8 = 1;

    /// Adds a page with whole packets.
    pub fn page(&mut self, serial: u32, flags: u8, position: i64, packets: &[&[u8]]) {
        let mut sizes = Vec::new();
        for packet in packets {
            sizes.resize(sizes.len() + packet.len() / 255, 255);
            sizes.push((packet.len() % 255) as u8);
        }
        self.part(serial, flags, position, &sizes, &packets.concat());
    }

    /// Adds a page with the sizes of its segments.
    pub fn part(&mut self, serial: u32, flags: u8, position: i64, sizes: &[u8], data: &[u8]) {
        let known = self.pages.iter().position(|page| page.0 == serial);
        let index = known.unwrap_or_else(|| {
            self.pages.push((serial, 0));
            self.pages.len() - 1
        });
        let mut page = b"OggS\0".to_vec();
        page.push(flags);
        page.extend(position.to_le_bytes());
        page.extend(serial.to_le_bytes());
        page.extend(self.pages[index].1.to_le_bytes());
        page.extend([0; 4]);
        page.push(sizes.len() as u8);
        page.extend(sizes);
        page.extend(data);
        Ogg::sign(&mut page);
        self.pages[index].1 += 1;
        self.data.extend(page);
    }

    /// Leaves out a page.
    pub fn lose(&mut self, serial: u32) {
        let mut pages = self.pages.iter_mut();
        pages.find(|page| page.0 == serial).unwrap().1 += 1;
    }

    /// Writes the checksum of a page.
    pub fn sign(page: &mut [u8]) {
        page[22..26].fill(0);
        let mut sum = 0u32;
        for &byte in page.iter() {
            sum ^= u32::from(byte) << 24;
            for _ in 0..8 {
                let is_high = sum >> 31 == 1;
                sum <<= 1;
                if is_high {
                    sum ^= 0x04c1_1db7;
                }
            }
        }
        page[22..26].copy_from_slice(&sum.to_le_bytes());
    }

    /// Adds the comments of a stream after the name of their packet.
    pub fn comments(&mut self, serial: u32, name: &[u8], comments: &[&str]) {
        let mut packet = [name, &[0; 4]].concat();
        packet.extend((comments.len() as u32).to_le_bytes());
        for comment in comments {
            packet.extend((comment.len() as u32).to_le_bytes());
            packet.extend(comment.as_bytes());
        }
        packet.push(1);
        self.page(serial, 0, 0, &[&packet]);
    }

    /// The first packet of a stream of OGM. The time of so many units is in 100
    /// nanoseconds, and the format has 8 bytes that depend on the kind.
    pub fn ogm(kind: &str, codec: &[u8; 4], time: u64, units: u64, format: &[u8; 8]) -> Vec<u8> {
        let mut out = vec![1];
        out.extend(kind.as_bytes());
        out.resize(9, 0);
        out.extend(codec);
        out.extend(56u32.to_le_bytes());
        out.extend(time.to_le_bytes());
        out.extend(units.to_le_bytes());
        out.extend([1, 0, 0, 0, 0, 0x40, 0, 0, 24, 0, 0, 0]);
        out.extend(format);
        out.extend([0; 4]);
        out
    }

    /// The first packet of Theora with 64x48 pixels and 25 pictures per second.
    pub fn theora() -> Vec<u8> {
        let mut out = b"\x80theora\x03\x02\x01\0\x04\0\x03\0\0\x40\0\0\x30\0\0".to_vec();
        out.extend([0, 0, 0, 25, 0, 0, 0, 1, 0, 0, 1, 0, 0, 1, 0, 0, 0, 0]);
        // 6 bits for the pictures after a key.
        out.extend((6u16 << 5).to_be_bytes());
        out
    }

    /// The first packet of Kate with a language of up to 15 letters. Its times are in
    /// milliseconds.
    pub fn kate(language: &str, headers: u8) -> Vec<u8> {
        let mut out = b"\x80kate\0\0\0\0\0\x07".to_vec();
        out.extend([headers, 0, 0, 0, 32]);
        out.resize(24, 0);
        out.extend(1000u32.to_le_bytes());
        out.extend(1u32.to_le_bytes());
        out.extend(language.as_bytes());
        out.resize(64, 0);
        out
    }
}

/// A property of a set in the headers of MXF: its tag and its value.
pub type MxfItem = (u16, Vec<u8>);

/// A track of MXF.
pub struct MxfTrack {
    /// 1 for pictures, 2 for sound and 3 for data.
    pub kind: u8,
    /// The end of the keys of its contents.
    pub number: [u8; 4],
    pub rate: [u32; 2],
    /// The number of the set that describes it, and what is in it.
    pub descriptor: (u8, Vec<MxfItem>),
    pub name: &'static str,
    pub language: &'static str,
}

/// An MXF file that is being written.
#[derive(Default)]
pub struct Mxf {
    pub tracks: Vec<MxfTrack>,
    /// The pictures and sound with their keys.
    pub contents: Vec<u8>,
    /// For each edit unit when it is shown, its flags, and where it is.
    pub index: Vec<(i8, u8, u64)>,
    /// If all edit units have the same size.
    pub unit_size: u32,
    /// The first edit unit to show, and how many.
    pub shown: (u64, u64),
    /// Whether it is divided into two partitions after some of the contents.
    pub split: Option<usize>,
}

/// What is missing at the end of an MXF file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MxfEnd {
    Complete,
    /// The list of the partitions.
    NoList,
    /// Everything after the contents.
    Cut,
}

impl Mxf {
    pub const PICTURE: [u8; 4] = [0x15, 1, 5, 1];
    pub const SOUND: [u8; 4] = [0x16, 1, 1, 1];
    pub const CLIP_PICTURE: [u8; 4] = [0x15, 1, 6, 1];
    /// MPEG-2, with a key for each picture or for all of them.
    pub const MPEG2: [u8; 8] = [0x0d, 1, 3, 1, 2, 4, 0x60, 1];
    pub const MPEG2_CLIP: [u8; 8] = [0x0d, 1, 3, 1, 2, 4, 0x60, 2];
    pub const WAVE: [u8; 8] = [0x0d, 1, 3, 1, 2, 6, 1, 0];

    pub fn label(end: [u8; 8]) -> Vec<u8> {
        [&[6, 0x0e, 0x2b, 0x34, 4, 1, 1, 1], &end[..]].concat()
    }

    /// A key, the length of what follows, and that.
    pub fn klv(key: [u8; 12], data: &[u8]) -> Vec<u8> {
        let size = (data.len() as u32).to_be_bytes();
        let start = [&[6, 0x0e, 0x2b, 0x34], &key[..], &[0x83], &size[1..]];
        [start.concat(), data.to_vec()].concat()
    }

    fn list(sizes: [u32; 2], items: &[u8]) -> Vec<u8> {
        [&sizes.map(u32::to_be_bytes).concat(), items].concat()
    }

    fn numbers(numbers: [u32; 2]) -> Vec<u8> {
        numbers.map(u32::to_be_bytes).concat()
    }

    pub fn track(&mut self, kind: u8, number: [u8; 4], descriptor: u8, items: &[MxfItem]) {
        self.tracks.push(MxfTrack {
            kind,
            number,
            rate: [25, 1],
            descriptor: (descriptor, items.to_vec()),
            name: "",
            language: "",
        });
    }

    /// A track with pictures of 720 x 576 pixels, for TVs with 16:9.
    pub fn video(&mut self, number: [u8; 4], container: [u8; 8], coding: [u8; 8]) {
        let items = [
            (0x3004, Mxf::label(container)),
            (0x3201, Mxf::label(coding)),
            (0x3203, vec![0, 0, 2, 0xd0]),
            (0x3202, vec![0, 0, 1, 0x20]),
            (0x320c, vec![1]),
            (0x320e, Mxf::numbers([16, 9])),
        ];
        self.track(1, number, 0x51, &items);
    }

    /// A track with uncompressed sound.
    pub fn sound(&mut self, number: [u8; 4], container: [u8; 8], channels: u8, bits: u8) {
        let items = [
            (0x3004, Mxf::label(container)),
            (0x3d03, Mxf::numbers([48000, 1])),
            (0x3d07, vec![0, 0, 0, channels]),
            (0x3d01, vec![0, 0, 0, bits]),
        ];
        self.track(2, number, 0x48, &items);
    }

    /// Starts an edit unit. It has something before its contents.
    pub fn unit(&mut self, shift: i8, flags: u8) {
        self.index.push((shift, flags, self.contents.len() as u64));
        let key = [2, 5, 1, 1, 0x0d, 1, 3, 1, 4, 1, 1, 0];
        self.contents.extend(Mxf::klv(key, &[0; 57]));
    }

    /// Adds pictures or sound.
    pub fn add(&mut self, number: [u8; 4], data: &[u8]) {
        let mut key = [1, 2, 1, 1, 0x0d, 1, 3, 1, 0, 0, 0, 0];
        key[8..].copy_from_slice(&number);
        self.contents.extend(Mxf::klv(key, data));
    }

    fn set(kind: u8, id: u8, items: &[MxfItem]) -> Vec<u8> {
        let mut data = Vec::new();
        for (tag, value) in [&[(0x3c0a, vec![id; 16])], items].concat() {
            data.extend(tag.to_be_bytes());
            data.extend((value.len() as u16).to_be_bytes());
            data.extend(value);
        }
        Mxf::klv([2, 0x53, 1, 1, 0x0d, 1, 1, 1, 1, 1, kind, 0], &data)
    }

    /// The sets that tell which tracks there are.
    fn metadata(&self) -> Vec<u8> {
        const FILE: [u8; 32] = [0xf1; 32];
        let refer = |ids: &[u8]| {
            let ids: Vec<_> = ids.iter().flat_map(|&id| [id; 16]).collect();
            Mxf::list([(ids.len() / 16) as u32, 16], &ids)
        };
        let mut sets = Vec::new();
        let count = self.tracks.len() as u8;
        // Each track has 10 numbers for its sets.
        let ids = |nth: u8| -> Vec<u8> { (0..count).map(|track| 10 + 10 * track + nth).collect() };
        for (track, all) in (0..).zip(&self.tracks) {
            let id = 10 + 10 * track;
            let kind = (0x0201, Mxf::label([1, 3, 2, 2, all.kind, 0, 0, 0]));
            let rate = (0x4b01, Mxf::numbers(all.rate));
            let number = [0, 0, 0, track + 2].to_vec();
            let name: Vec<u8> = all.name.encode_utf16().flat_map(u16::to_be_bytes).collect();
            let shown = self.shown;
            // In what is shown, and in the contents of the file.
            for (from, name, package, start) in [(0, name, FILE, shown.0), (4, vec![], [0; 32], 0)]
            {
                let mut items = vec![
                    (0x4801, number.clone()),
                    (0x4804, all.number.to_vec()),
                    (0x4803, vec![id + from + 1; 16]),
                    rate.clone(),
                ];
                if !name.is_empty() {
                    items.push((0x4802, name));
                }
                let duration = (0x0202, shown.1.to_be_bytes().to_vec());
                sets.extend(Mxf::set(0x3b, id + from, &items));
                let sequence = [
                    kind.clone(),
                    duration.clone(),
                    (0x1001, refer(&[id + from + 2])),
                ];
                sets.extend(Mxf::set(0x0f, id + from + 1, &sequence));
                let clip = [
                    kind.clone(),
                    duration,
                    (0x1101, package.to_vec()),
                    (0x1102, number.clone()),
                    (0x1201, start.to_be_bytes().to_vec()),
                ];
                sets.extend(Mxf::set(0x11, id + from + 2, &clip));
            }
            let mut items = all.descriptor.1.clone();
            items.extend([(0x3006, number.clone()), (0x3001, Mxf::numbers(all.rate))]);
            if !all.language.is_empty() {
                items.push((0x8001, all.language.as_bytes().to_vec()));
            }
            sets.extend(Mxf::set(all.descriptor.0, id + 8, &items));
        }
        let several = [
            (0x3f01, refer(&ids(8))),
            (0x3004, Mxf::label([0x0d, 1, 3, 1, 2, 0x7f, 1, 0])),
        ];
        [
            Mxf::set(0x2f, 1, &[(0x3b08, vec![2; 16])]),
            Mxf::set(
                0x36,
                2,
                &[(0x4401, vec![0xf0; 32]), (0x4403, refer(&ids(0)))],
            ),
            Mxf::set(
                0x37,
                3,
                &[
                    (0x4401, FILE.to_vec()),
                    (0x4403, refer(&ids(4))),
                    (0x4701, vec![4; 16]),
                ],
            ),
            Mxf::set(0x44, 4, &several),
            Mxf::set(
                0x23,
                5,
                &[
                    (0x2701, FILE.to_vec()),
                    (0x3f07, vec![0, 0, 0, 1]),
                    (0x3f06, vec![0, 0, 0, 2]),
                ],
            ),
            sets,
        ]
        .concat()
    }

    fn segment(&self) -> Vec<u8> {
        let mut entries = Vec::new();
        for &(shift, flags, offset) in &self.index {
            entries.extend([shift as u8, 0, flags]);
            entries.extend(offset.to_be_bytes());
        }
        let count = self.index.len() as u32;
        let mut items = vec![
            (0x3f0b, Mxf::numbers([25, 1])),
            (0x3f0c, vec![0; 8]),
            (0x3f0d, u64::from(count).to_be_bytes().to_vec()),
            (0x3f05, self.unit_size.to_be_bytes().to_vec()),
            (0x3f06, vec![0, 0, 0, 2]),
            (0x3f07, vec![0, 0, 0, 1]),
        ];
        if self.unit_size == 0 {
            items.push((0x3f0a, Mxf::list([count, 11], &entries)));
        }
        let mut data = Vec::new();
        for (tag, value) in items {
            data.extend(u16::to_be_bytes(tag));
            data.extend((value.len() as u16).to_be_bytes());
            data.extend(value);
        }
        Mxf::klv([2, 0x53, 1, 1, 0x0d, 1, 2, 1, 1, 0x10, 1, 0], &data)
    }

    /// The start of a partition. `kind` is 2 for the header, 3 for contents and 4 for
    /// the end. Then come its place, that of the one before it, that of the last one,
    /// the size of the headers, and how much of the contents came before.
    fn partition(kind: u8, places: [usize; 5], has_contents: bool) -> Vec<u8> {
        let mut data = vec![0, 1, 0, 3, 0, 0, 0, 1];
        let [this, previous, footer, headers, before] = places.map(|place| place as u64);
        for number in [this, previous, footer, headers, 0] {
            data.extend(number.to_be_bytes());
        }
        data.extend([0; 4]);
        data.extend(before.to_be_bytes());
        data.extend([0, 0, 0, has_contents.into()]);
        data.extend(Mxf::label([0x0d, 1, 2, 1, 1, 1, 9, 0]));
        data.extend([0, 0, 0, 0, 0, 0, 0, 16]);
        Mxf::klv([2, 5, 1, 1, 0x0d, 1, 2, 1, 1, kind, 4, 0], &data)
    }

    pub fn write(&self, end: MxfEnd) -> Vec<u8> {
        let mut primer = Mxf::list([1, 18], &0x8001u16.to_be_bytes());
        primer.extend([6, 0x0e, 0x2b, 0x34, 1, 1, 1, 7]);
        primer.extend([3, 1, 1, 2, 3, 0x15, 0, 0]);
        let primer = Mxf::klv([2, 5, 1, 1, 0x0d, 1, 2, 1, 1, 5, 1, 0], &primer);
        let headers = [primer, self.metadata()].concat();
        let size = Mxf::partition(2, [0; 5], true).len();
        let at = self.split.unwrap_or(self.contents.len());
        let (first, second) = self.contents.split_at(at);
        let middle = size + headers.len() + first.len();
        let last = match self.split {
            Some(_) => middle + size + second.len(),
            None => middle,
        };
        let known = if end == MxfEnd::Cut { 0 } else { last };

        let mut data = Mxf::partition(2, [0, 0, known, headers.len(), 0], true);
        data.extend(headers);
        data.extend(first);
        let mut places = vec![(1, 0)];
        if self.split.is_some() {
            data.extend(Mxf::partition(3, [middle, 0, known, 0, at], true));
            data.extend(second);
            places.push((1, middle));
        }
        if end == MxfEnd::Cut {
            return data;
        }
        let previous = places[places.len() - 1].1;
        places.push((0, last));
        data.extend(Mxf::partition(4, [last, previous, last, 0, 0], false));
        if !self.index.is_empty() {
            data.extend(self.segment());
        }
        if end == MxfEnd::Complete {
            let mut list = Vec::new();
            for (body, place) in places {
                list.extend(u32::to_be_bytes(body));
                list.extend((place as u64).to_be_bytes());
            }
            let size = (list.len() + 24) as u32;
            list.extend(size.to_be_bytes());
            data.extend(Mxf::klv([2, 5, 1, 1, 0x0d, 1, 2, 1, 1, 0x11, 1, 0], &list));
        }
        data
    }
}

/// A picture of MPEG-2 with 720 x 576 pixels. `kind` is 1 for I, 2 for P and 3 for B.
/// `order` is when it is shown after the last I picture.
pub fn mxf_picture(kind: u8, order: u16) -> Vec<u8> {
    let mut data = Vec::new();
    if kind == 1 {
        data.extend([0, 0, 1, 0xb3, 0x2d, 2, 0x40, 0x33, 0xff, 0xff, 0xe0, 0x18]);
        data.extend([0, 0, 1, 0xb5, 0x14, 0x82, 0, 1, 0, 0]);
    }
    let start = order << 6 | u16::from(kind) << 3 | 7;
    data.extend([0, 0, 1, 0]);
    data.extend(start.to_be_bytes());
    data.extend([0xff, 0xf8]);
    data.extend([0, 0, 1, 0xb5, 0x8f, 0xff, 0xf3, 0x41, 0x80]);
    data.extend([0, 0, 1, 1, 0x12, kind, order as u8 + 1, 0x55]);
    data
}
