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

    /// Adds a stream as in DVR-MS, with what Windows says about its type.
    pub fn binary(&mut self, number: u16, media_type: &[u8]) {
        let kind = "3AFB65E2-47EF-40F2-AC2C-70A90D71D343";
        let properties = Asf::properties(kind, number, media_type, &[]);
        self.header.extend(properties);
    }

    /// Says that the payloads of a stream have the times of DVR-MS.
    pub fn has_recorded_times(&mut self, number: u16) {
        let mut data = vec![0; 48];
        data.extend(number.to_le_bytes());
        data.extend([0; 10]);
        data.extend([0, 0, 1, 0]);
        data.extend(guid("FD3CC02A-06DB-4CFA-801C-7212D38745E4"));
        data.extend([48, 0, 0, 0, 0, 0]);
        let object = asf_object("14E6A5CB-C672-4332-8399-A96952065B5A", &data);
        self.extension.extend(object);
    }

    /// Adds a part of a stream as in DVR-MS, with when it starts and ends.
    pub fn record(&mut self, stream: u8, object: u8, times: WtvTimes, contents: &[u8]) {
        const PART: usize = 100;
        let mut extension = vec![0; 8];
        extension.extend(times.0.to_le_bytes());
        extension.extend(times.1.to_le_bytes());
        extension.extend(times.2.to_le_bytes());
        extension.resize(48, 0);
        for (number, part) in contents.chunks(PART).enumerate() {
            let mut data = vec![0x82, 0, 0, 0x11, 0x5d, 0, 0, 0, 0, 0, 0, 0, 0, 0x81];
            data.extend([0x80 | stream, object]);
            data.extend(((number * PART) as u32).to_le_bytes());
            data.push(56);
            data.extend((contents.len() as u32).to_le_bytes());
            data.extend([0; 4]);
            data.extend(&extension);
            data.extend((part.len() as u16).to_le_bytes());
            data.extend(part);
            let padding = (Asf::PACKET - data.len()) as u16;
            data[5..7].copy_from_slice(&padding.to_le_bytes());
            data.resize(Asf::PACKET, 0);
            self.data.extend(data);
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

/// What frames of DV that are made here are like.
#[derive(Debug, Clone, Copy)]
pub struct Dv {
    /// 25 frames per second instead of 29.97.
    pub is_50: bool,
    /// How many times 25 Mbit/s.
    pub channels: usize,
    pub is_wide: bool,
    /// 0 for 48000 Hz, 1 for 44100 Hz, 2 for 32000 Hz.
    pub rate: u8,
    /// Two tracks with 12 bits instead of one with 16.
    pub has_12_bits: bool,
    /// How many samples there are.
    pub samples: usize,
}

impl Default for Dv {
    fn default() -> Dv {
        Dv {
            is_50: false,
            channels: 1,
            is_wide: false,
            rate: 0,
            has_12_bits: false,
            samples: 1602,
        }
    }
}

impl Dv {
    const SEQUENCE: usize = 12000;

    fn sequences(&self) -> usize {
        if self.is_50 { 12 } else { 10 }
    }

    pub fn size(&self) -> usize {
        self.sequences() * self.channels * Dv::SEQUENCE
    }

    /// A frame whose pictures only have a number. The sound is that of a function,
    /// which gets the number of the track, the side and the sample.
    pub fn frame(&self, content: u8, sound: impl Fn(usize, usize, usize) -> i16) -> Vec<u8> {
        let mut out = vec![content; self.size()];
        let sequences = self.sequences();
        for (index, block) in out.chunks_mut(80).enumerate() {
            let place = index % 150;
            let (kind, number) = match place {
                0 => (0, 0),
                1..3 => (1, place - 1),
                3..6 => (2, place - 3),
                _ if place % 16 == 6 => (3, place / 16),
                _ => (4, (place - 6) / 16 * 15 + (place - 6) % 16 - 1),
            };
            let sequence = index / 150;
            let channel = sequence / sequences;
            block[0] = (kind << 5) | 0x1f;
            block[1] = ((sequence % sequences) as u8) << 4 | (channel as u8 & 1) << 3 | 7;
            block[2] = number as u8;
            if matches!(kind, 0..=3) {
                block[3..].fill(0xff);
            }
        }
        let hertz = if self.is_50 { 0x20 } else { 0 };
        let kind = [0, 0, 4, 0, 0x14][self.channels];
        for (number, sequence) in out.chunks_mut(Dv::SEQUENCE).enumerate() {
            sequence[3] = if self.is_50 { 0xbf } else { 0x3f };
            sequence[4] = 0x68;
            let at = if number % 2 == 0 { 448 } else { 243 };
            sequence[at..at + 5].copy_from_slice(&[0x60, 0xff, 0xff, hertz | kind, 0xff]);
            let wide = if self.is_wide { 0xca } else { 0xc8 };
            sequence[at + 5..at + 10].copy_from_slice(&[0x61, 0x33, wide, 0xfc, 0xff]);
        }
        self.sound(&mut out, sound);
        out
    }

    fn sound(&self, out: &mut [u8], sound: impl Fn(usize, usize, usize) -> i16) {
        let half = self.sequences() / 2;
        let least = match self.is_50 {
            true => [1896, 1742, 1264],
            false => [1580, 1452, 1053],
        };
        let more = 0xc0 | (self.samples - least[usize::from(self.rate)]) as u8;
        let format = 0xc0 | self.rate << 3 | u8::from(self.has_12_bits);
        let kind = [0, 0, 2, 0, 3][self.channels];
        for (number, sequence) in out.chunks_mut(Dv::SEQUENCE).enumerate() {
            let at = [3, 0][number % self.sequences() % 2] * 1280 + 483;
            let hertz = if self.is_50 { 0x20 } else { 0 };
            sequence[at..at + 5].copy_from_slice(&[0x50, more, 0, 0xc0 | hertz | kind, format]);
        }
        let parts = out.chunks_mut(half * Dv::SEQUENCE);
        for (number, part) in parts.enumerate() {
            for sample in 0..self.samples {
                let third = sample % 3;
                let sequence = (sample / 3 + 2 * third) % half;
                let block = 3 * third + sample % (half * 9) / (half * 3);
                let place = sequence * Dv::SEQUENCE + 480 + block * 1280 + 8;
                let index = sample / (half * 9);
                if self.has_12_bits {
                    let [left, right] = [0, 1].map(|side| sound(number, side, sample) as u16);
                    let low = (left as u8) << 4 | right as u8 & 15;
                    let bytes = [(left >> 4) as u8, (right >> 4) as u8, low];
                    part[place + 3 * index..][..3].copy_from_slice(&bytes);
                } else {
                    let value = sound(number / 2, number % 2, sample);
                    part[place + 2 * index..][..2].copy_from_slice(&value.to_be_bytes());
                }
            }
        }
    }
}

/// A GXF file that is being written.
#[derive(Default)]
pub struct Gxf {
    pub data: Vec<u8>,
}

/// The tags of a track in a map, with a number each.
pub type GxfTags<'a> = &'a [(u8, u32)];

impl Gxf {
    pub fn packet(&mut self, kind: u8, contents: &[u8]) {
        self.data.extend([0, 0, 0, 0, 1, kind]);
        self.data.extend((contents.len() as u32 + 16).to_be_bytes());
        self.data.extend([0, 0, 0, 0, 0xe1, 0xe2]);
        self.data.extend(contents);
    }

    /// Lists tracks with the kind, the number and tags.
    pub fn map(&mut self, tracks: &[(u8, u8, GxfTags)]) {
        let material = b"\x40\x0aWhiplash\0\0\x41\x04\0\0\0\0";
        let mut list = Vec::new();
        for (kind, number, tags) in tracks {
            let mut data = b"\x4c\x06clip.V".to_vec();
            for (tag, value) in *tags {
                data.extend([*tag, 4]);
                data.extend(value.to_be_bytes());
            }
            list.extend([kind | 0x80, number | 0xc0]);
            list.extend((data.len() as u16).to_be_bytes());
            list.extend(data);
        }
        let mut contents = vec![0xe0, 0xff];
        for part in [&material[..], &list] {
            contents.extend((part.len() as u16).to_be_bytes());
            contents.extend(part);
        }
        self.packet(0xbc, &contents);
    }

    /// Adds a picture or something else of a track with its time in fields.
    pub fn media(&mut self, kind: u8, number: u8, time: u32, details: u32, data: &[u8]) {
        let mut contents = vec![kind, number];
        // The first time is not the one that counts.
        contents.extend((time + 1000).to_be_bytes());
        contents.extend(details.to_be_bytes());
        contents.extend(time.to_be_bytes());
        contents.extend([1, 0]);
        contents.extend(data);
        self.packet(0xbf, &contents);
    }

    /// Adds MPEG-2 video, filled up to a multiple of 4.
    pub fn mpeg(&mut self, number: u8, time: u32, picture: &[u8]) {
        let kind = picture_kind(picture);
        let mut data = picture.to_vec();
        data.resize(data.len().next_multiple_of(4), 0);
        self.media(12, number, time, kind << 24 | picture.len() as u32, &data);
    }

    /// Adds 32768 samples with 16 bits, of which only some are part of the recording.
    pub fn sound(&mut self, number: u8, time: u32, range: [u32; 2], content: u8) {
        let details = range[0] << 16 | range[1];
        self.media(10, number, time, details, &vec![content; 65536]);
    }
}

/// 1 for a picture of its own, 2 with references, and 3 for a B-frame. 0 if it is
/// something else.
fn picture_kind(picture: &[u8]) -> u32 {
    let start = picture.windows(4).position(|code| code == [0, 0, 1, 0]);
    start.map_or(0, |start| u32::from(picture[start + 5] >> 3 & 7))
}

/// A picture of MPEG-2 with 720x576 pixels and 25 frames per second. The kind is I, P or
/// B, and only I has headers.
pub fn mpeg2(kind: char, number: u16, size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    if kind == 'I' {
        out.extend([
            0, 0, 1, 0xb3, 0x2d, 0x02, 0x40, 0x23, 0xff, 0xff, 0xe0, 0x18,
        ]);
        out.extend([0, 0, 1, 0xb5, 0x14, 0x82, 0, 1, 0, 0]);
    }
    let code = [('I', 1), ('P', 2), ('B', 3)]
        .into_iter()
        .find(|one| one.0 == kind);
    out.extend([0, 0, 1, 0, (number >> 2) as u8]);
    out.extend([(number << 6) as u8 | code.unwrap().1 << 3, 0xff, 0xf8]);
    out.extend([0, 0, 1, 0xb5, 0x8f, 0xff, 0xf3, 0x41, 0x80]);
    out.extend([0, 0, 1, 1]);
    out.resize(out.len() + size, 0x55);
    out
}

/// An LXF file that is being written.
pub struct Lxf {
    pub data: Vec<u8>,
    /// The version of the headers.
    version: u32,
}

impl Lxf {
    pub fn new(version: u32) -> Lxf {
        let mut lxf = Lxf {
            data: Vec::new(),
            version,
        };
        lxf.packet(2, 0, 0, &[1, 120, 4], &[0; 124]);
        lxf
    }

    /// Adds a packet with its time, how long it lasts, and more numbers for the header.
    pub fn packet(&mut self, kind: u32, time: u64, units: u64, more: &[u32], data: &[u8]) {
        let size = if self.version == 0 { 60 } else { 72 };
        let mut numbers = vec![self.version, size, kind, 0];
        if self.version == 0 {
            numbers.extend([time as u32, units as u32]);
        } else {
            for number in [time, units] {
                numbers.extend([number as u32, (number >> 32) as u32]);
            }
        }
        numbers.extend(more);
        let mut header = b"LEITCH\0\0".to_vec();
        header.extend(numbers.iter().flat_map(|number| number.to_le_bytes()));
        header.resize(size as usize, 0);
        Lxf::sign(&mut header);
        self.data.extend(header);
        self.data.extend(data);
    }

    /// Sets the last number of a header so that all together are 0.
    pub fn sign(header: &mut [u8]) {
        let last = header.len() - 4;
        let numbers = header[..last].chunks(4);
        let numbers = numbers.map(|part| u32::from_le_bytes(part.try_into().unwrap()));
        let sum = numbers.fold(0, u32::wrapping_add);
        header[last..].copy_from_slice(&sum.wrapping_neg().to_le_bytes());
    }

    /// Adds a picture. There are 5 bytes with something else before it.
    pub fn video(&mut self, codec: u32, time: u64, units: u64, kind: u32, picture: &[u8]) {
        let more = [kind << 22 | codec, picture.len() as u32, 0, 2, 0, 3];
        self.packet(0, time, units, &more, &[&[9; 5], picture].concat());
    }

    /// Adds sound, with one channel after the other.
    pub fn sound(&mut self, bits: u32, time: u64, units: u64, channels: &[&[u8]]) {
        let mask = (1 << channels.len()) - 1;
        let mut more = vec![bits << 6 | bits, mask, channels[0].len() as u32];
        if self.version == 0 {
            more.splice(0..0, [0, 0]);
        }
        self.packet(1, time, units, &more, &channels.concat());
    }
}

/// What Windows says about the type of a stream: `AM_MEDIA_TYPE`, as in files.
pub fn media_type(kind: &str, subtype: &str, format_kind: &str, format: &[u8]) -> Vec<u8> {
    let mut data = [guid(kind), guid(subtype)].concat();
    data.extend([0; 12]);
    data.extend(guid(format_kind));
    data.extend((format.len() as u32).to_le_bytes());
    data.extend(format);
    data
}

/// When a part starts and ends, in units of 100 nanoseconds, and flags for captions. -1
/// if it continues the one before.
pub type WtvTimes = (i64, i64, u32);

/// A WTV file that is being written.
#[derive(Default)]
pub struct Wtv {
    pub timeline: Vec<u8>,
    /// What the file says about the recording.
    pub attributes: Vec<u8>,
    /// Whether it has large sectors, as it is usual.
    pub is_large: bool,
}

impl Wtv {
    pub const SECTOR: usize = 4096;
    pub const DATA: &str = "C2D2C395-9A7E-11DA-8BF7-0007E95EAD8D";
    pub const PROTECTION: &str = "40749583-6B9D-4EEC-B43C-67A1801E1A9B";

    pub fn chunk(&mut self, kind: &str, stream: u32, contents: &[u8]) {
        self.timeline.extend(guid(kind));
        let size = contents.len() as u32 + 32;
        self.timeline.extend(size.to_le_bytes());
        self.timeline.extend(stream.to_le_bytes());
        self.timeline.extend([0; 8]);
        self.timeline.extend(contents);
        let size = self.timeline.len().next_multiple_of(8);
        self.timeline.resize(size, 0);
    }

    pub fn stream(&mut self, stream: u32, media_type: &[u8]) {
        let contents = [&[0; 28], media_type].concat();
        self.chunk("2313A4ED-BF2D-454F-AD8A-D95BA7F91FEE", stream, &contents);
    }

    /// Adds something that is said about a stream, whose contents start after some
    /// other bytes.
    pub fn detail(&mut self, kind: &str, stream: u32, start: usize, contents: &[u8]) {
        let contents = [&vec![0; start], contents].concat();
        self.chunk(kind, stream, &contents);
    }

    /// Adds a part of a stream.
    pub fn add(&mut self, stream: u32, times: WtvTimes, data: &[u8]) {
        let mut contents = vec![0; 8];
        contents.extend(times.0.to_le_bytes());
        contents.extend(times.1.to_le_bytes());
        contents.extend([0; 8]);
        contents.extend(times.2.to_le_bytes());
        contents.resize(48, 0);
        let kind = "1BE6055B-A997-4349-8817-1A655A298A97";
        self.chunk(kind, stream, &contents);
        self.chunk(Wtv::DATA, stream, data);
    }

    pub fn attribute(&mut self, name: &str, kind: u32, value: &[u8]) {
        let start = guid("6DD7FE5A-1DC8-4A8F-9922-FAB11C381453");
        self.attributes.extend(start);
        self.attributes.extend(kind.to_le_bytes());
        self.attributes.extend((value.len() as u32).to_le_bytes());
        self.attributes.extend(utf16(name));
        self.attributes.extend(value);
    }

    fn entry(name: &str, size: u64, first: u32, depth: u32) -> Vec<u8> {
        let mut data = guid("9174B792-7059-4470-88DF-063B82CC213D");
        let name = utf16(name);
        data.extend((48 + name.len() as u16).to_le_bytes());
        data.extend([0; 6]);
        data.extend(size.to_le_bytes());
        data.extend((name.len() as u32 / 2).to_le_bytes());
        data.extend([0; 4]);
        data.extend(name);
        data.extend(first.to_le_bytes());
        data.extend(depth.to_le_bytes());
        data
    }

    /// Writes the file. The sectors of the timeline are there from the last one to the
    /// first one.
    pub fn write(&self) -> Vec<u8> {
        const IS_SMALL: u64 = 1 << 63;
        // The start, the directory, the attributes, and lists of sectors.
        const FIRST: usize = 5;
        let (sector, flag) = match self.is_large {
            true => (Wtv::SECTOR * 64, 0),
            false => (Wtv::SECTOR, IS_SMALL),
        };
        let sectors: Vec<_> = self.timeline.chunks(sector).collect();
        let count = sectors.len();
        let mut out = guid("2000D8B7-4937-11DA-A64E-0007E95EAD8D");
        let directory = [
            Wtv::entry("timeline", self.timeline.len() as u64 | flag, 3, 2),
            Wtv::entry(
                "table.0.entries.legacy_attrib",
                self.attributes.len() as u64 | IS_SMALL,
                2,
                0,
            ),
        ];
        let directory = directory.concat();
        out.resize(48, 0);
        out.extend((directory.len() as u32).to_le_bytes());
        out.extend([0, 0, 0, 0, 1, 0, 0, 0]);
        let mut add = |number: usize, data: &[u8]| {
            out.resize(number * Wtv::SECTOR, 0);
            out.extend(data);
        };
        add(1, &directory);
        add(2, &self.attributes);
        add(3, &4u32.to_le_bytes());
        let place = |number: usize| FIRST + (count - 1 - number) * sector / Wtv::SECTOR;
        let list = (0..count).flat_map(|number| (place(number) as u32).to_le_bytes());
        add(4, &list.collect::<Vec<_>>());
        for number in (0..count).rev() {
            add(place(number), sectors[number]);
        }
        out.resize(out.len().next_multiple_of(Wtv::SECTOR), 0);
        out
    }
}

/// A PVA file that is being written.
#[derive(Default)]
pub struct Pva {
    pub data: Vec<u8>,
    counters: [u8; 2],
}

impl Pva {
    fn packet(&mut self, stream: u8, flags: u8, contents: &[u8]) {
        let counter = &mut self.counters[usize::from(stream) - 1];
        self.data
            .extend([b'A', b'V', stream, *counter, 0x55, flags]);
        self.data.extend((contents.len() as u16).to_be_bytes());
        self.data.extend(contents);
        *counter = counter.wrapping_add(1);
    }

    /// Adds a picture with a time in units of 1/90000 seconds, in packets of up to `size`
    /// bytes.
    pub fn video(&mut self, time: u64, data: &[u8], size: usize) {
        for (index, part) in data.chunks(size).enumerate() {
            match index {
                0 => self.packet(1, 0x10, &[&(time as u32).to_be_bytes(), part].concat()),
                _ => self.packet(1, 0, part),
            }
        }
    }

    /// Adds a PES packet with sound.
    pub fn sound(&mut self, id: u8, time: u64, data: &[u8], size: usize) {
        let mut pes = pes(Some(time), data);
        pes[3] = id;
        for (index, part) in pes.chunks(size).enumerate() {
            self.packet(2, if index == 0 { 0x10 } else { 0 }, part);
        }
    }
}

/// A recording of TiVo that is being written.
#[derive(Default)]
pub struct Ty {
    pub data: Vec<u8>,
    /// The entries and the contents of the chunk that is not full.
    list: Vec<u8>,
    contents: Vec<u8>,
}

impl Ty {
    pub const CHUNK: usize = 128 << 10;

    /// The chunk that describes a part of a recording.
    pub fn master(&mut self) {
        self.end_chunk();
        self.data
            .extend([0xf5, 0x46, 0x7a, 0xbd, 0, 0, 0, 2, 0, 2, 0, 0]);
        self.data
            .resize(self.data.len().next_multiple_of(Ty::CHUNK), 0);
    }

    pub fn end_chunk(&mut self) {
        if self.list.is_empty() {
            return;
        }
        let count = (self.list.len() / 16) as u16;
        self.data.extend(count.to_le_bytes());
        self.data.extend([0, 0x80]);
        self.data.append(&mut self.list);
        self.data.append(&mut self.contents);
        self.data
            .resize(self.data.len().next_multiple_of(Ty::CHUNK), 0);
    }

    fn entry(&mut self, value: u32, part: u8, kind: u8) {
        if 4 + self.list.len() + 16 + self.contents.len() >= Ty::CHUNK {
            self.end_chunk();
        }
        let start = (value << 4 | u32::from(part)).to_be_bytes();
        self.list.extend(&start[1..]);
        self.list.push(kind);
        self.list.extend([0; 12]);
    }

    pub fn record(&mut self, part: u8, kind: u8, data: &[u8]) {
        if 4 + self.list.len() + 16 + self.contents.len() + data.len() > Ty::CHUNK {
            self.end_chunk();
        }
        self.entry(data.len() as u32, part, kind);
        self.contents.extend(data);
    }

    pub fn captions(&mut self, field: u8, pair: [u8; 2]) {
        self.entry(0x80000 | u32::from(u16::from_be_bytes(pair)), 14, field);
    }

    /// Adds a picture of MPEG-2, whose headers are in records of their own.
    pub fn video(&mut self, time: u64, data: &[u8]) {
        let mut header = pes(Some(time), &[]);
        header[3..6].copy_from_slice(&[0xe0, 0, 0]);
        let find = |code: u8| data.windows(4).position(|start| start == [0, 0, 1, code]);
        let picture = find(0).unwrap();
        let kind = [0, 8, 10, 11][usize::from(data[picture + 5] >> 3 & 7)];
        if picture == 0 {
            self.record(kind, 0xe0, &[&header, data].concat());
            return;
        }
        let group = find(0xb8).unwrap_or(picture);
        self.record(7, 0xe0, &[&header, &data[..group]].concat());
        self.record(12, 0xe0, &data[group..picture]);
        self.record(kind, 0xe0, &data[picture..]);
    }

    pub fn sound(&mut self, part: u8, id: u8, time: u64, data: &[u8]) {
        let mut pes = pes(Some(time), data);
        pes[3] = id;
        self.record(part, 0xc0, &pes);
    }
}

/// A TAR archive with some files.
pub fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in files {
        let mut header = name.as_bytes().to_vec();
        header.resize(512, 0);
        header[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
        header[156] = b'0';
        header[148..156].fill(b' ');
        let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
        header[148..154].copy_from_slice(format!("{sum:06o}").as_bytes());
        header[154] = 0;
        out.extend(header);
        out.extend(*data);
        out.resize(out.len().next_multiple_of(512), 0);
    }
    out.resize(out.len() + 1024, 0);
    out
}

/// The header of an encrypted `.TiVo` file, with what follows it.
pub fn protected(is_transport_stream: bool, stream: &[u8]) -> Vec<u8> {
    let kind = if is_transport_stream { 0x2d } else { 0x1d };
    let mut out = b"TiVo\0\x04\0".to_vec();
    out.extend([kind, 0, 0, 0, 0, 8, 0, 0, 1]);
    out.resize(2048, 0);
    out.extend(stream);
    out
}

/// The start of each kind of packet in NUT that is not a frame.
pub const NUT_MAIN: &[u8; 8] = b"NM\x7a\x56\x1f\x5f\x04\xad";
pub const NUT_STREAM: &[u8; 8] = b"NS\x11\x40\x5b\xf2\xf9\xdb";
pub const NUT_SYNC: &[u8; 8] = b"NK\xe4\xad\xee\xca\x45\x69";
pub const NUT_INFO: &[u8; 8] = b"NI\xab\x68\xb5\x96\xba\x78";
pub const NUT_INDEX: &[u8; 8] = b"NX\xdd\x67\x2f\x23\xe6\x4e";

/// A NUT file that is being written. Its units of time are milliseconds, or 1/8000
/// seconds for sound.
pub struct Nut {
    pub data: Vec<u8>,
}

impl Nut {
    pub const KEY: u64 = 1;
    /// The time, stream and size are there. All frames here have them.
    const USUAL: u64 = 8 | 16 | 32;
    pub const CHECKSUM: u64 = 64;
    pub const SIDE_DATA: u64 = 256;
    pub const ELIDED: u64 = 1024;
    /// How many bits of the time are stored if it is close to the one before.
    pub const BITS: u32 = 7;

    /// A number in parts of 7 bits.
    pub fn number(value: u64) -> Vec<u8> {
        let count = (64 - value.leading_zeros()).div_ceil(7).max(1);
        let part = |index: u32| (value >> (7 * index)) as u8 & 127 | u8::from(index > 0) << 7;
        (0..count).rev().map(part).collect()
    }

    pub fn signed(value: i64) -> Vec<u8> {
        Nut::number(value.unsigned_abs() * 2 - u64::from(value > 0))
    }

    pub fn sized(data: &[u8]) -> Vec<u8> {
        [&Nut::number(data.len() as u64), data].concat()
    }

    /// Text with a name.
    pub fn named(name: &str, text: &str) -> Vec<u8> {
        let (name, text) = (Nut::sized(name.as_bytes()), Nut::sized(text.as_bytes()));
        [name, Nut::signed(-1), text].concat()
    }

    pub fn checksum(data: &[u8]) -> [u8; 4] {
        let sum = data.iter().fold(0, |crc: u32, &byte| {
            (0..8).fold(crc ^ u32::from(byte) << 24, |crc, _| {
                crc << 1 ^ (0x04c1_1db7 & (crc >> 31).wrapping_neg())
            })
        });
        sum.to_be_bytes()
    }

    /// Starts a file. `flags` are those of version 4, and 2 leaves out syncpoints.
    pub fn new(streams: usize, flags: Option<u64>) -> Nut {
        let mut nut = Nut {
            data: b"nut/multimedia container\0".to_vec(),
        };
        let mut data = match flags {
            Some(_) => vec![4, 1],
            None => vec![3],
        };
        data.push(streams as u8);
        data.extend(Nut::number(10_000));
        data.push(2);
        data.extend([1, 0x87, 0x68, 1, 0xbe, 0x40]);
        // No frame starts with 0. After all others, there are flags.
        data.extend([0xc0, 0, 0, 0xa0, 0, 6, 0, 1, 0, 0, 0, 0x81, 0x7e]);
        // Bytes that can be left out.
        data.extend([2, 3, 0, 0, 1, 2, 0xff, 0xfd]);
        data.extend(flags.map(|flags| flags as u8));
        nut.block(NUT_MAIN, &data);
        nut
    }

    /// Adds a packet that is not a frame.
    pub fn block(&mut self, kind: &[u8; 8], contents: &[u8]) {
        let mut start = [&kind[..], &Nut::number(contents.len() as u64 + 4)].concat();
        if contents.len() + 4 > 4096 {
            start.extend(Nut::checksum(&start));
        }
        self.data.extend(start);
        self.data.extend(contents);
        self.data.extend(Nut::checksum(contents));
    }

    /// Describes a stream, with the size of the video, or the sample rate and channels
    /// of the sound.
    pub fn stream(&mut self, number: u8, class: u8, tag: &[u8], config: &[u8], size: [u64; 2]) {
        let mut data = vec![number, class];
        data.extend(Nut::sized(tag));
        // At most 2 seconds from one frame to the next.
        let most = if class == 1 { 16000 } else { 2000 };
        data.extend([u8::from(class == 1), Nut::BITS as u8]);
        data.extend(Nut::number(most));
        data.extend([0, 0]);
        data.extend(Nut::sized(config));
        match class {
            0 => data.extend([Nut::number(size[0]), Nut::number(size[1]), vec![4, 3, 0]].concat()),
            1 => data.extend([Nut::number(size[0]), vec![1], Nut::number(size[1])].concat()),
            _ => {}
        }
        self.block(NUT_STREAM, &data);
    }

    /// Tells something about a stream.
    pub fn info(&mut self, stream: u8, texts: &[(&str, &str)]) {
        let mut data = vec![stream + 1, 0, 0, 0, texts.len() as u8];
        data.extend(texts.iter().flat_map(|(name, text)| Nut::named(name, text)));
        self.block(NUT_INFO, &data);
    }

    /// Adds a syncpoint with a time in milliseconds.
    pub fn sync(&mut self, time: u64) {
        let data = [Nut::number(time * 2), vec![0]].concat();
        self.block(NUT_SYNC, &data);
    }

    /// Adds a frame with its whole time, in the units of the stream. For
    /// [`Nut::ELIDED`], it starts with the first of the bytes that can be left out.
    pub fn frame(&mut self, stream: u8, time: u64, flags: u64, data: &[u8]) {
        self.coded_frame(stream, time + (1 << Nut::BITS), flags, data);
    }

    /// The same, but with the time as it is stored.
    pub fn coded_frame(&mut self, stream: u8, time: u64, flags: u64, data: &[u8]) {
        let mut head = vec![1];
        head.extend(Nut::number(Nut::USUAL | flags));
        head.push(stream);
        head.extend(Nut::number(time));
        head.extend(Nut::number(data.len() as u64));
        let mut data = data;
        if flags & Nut::ELIDED != 0 {
            head.push(1);
            data = data.strip_prefix(&[0, 0, 1]).unwrap();
        }
        if flags & Nut::CHECKSUM != 0 {
            head.extend(Nut::checksum(&head));
        }
        self.data.extend(head);
        self.data.extend(data);
    }
}

/// Bink with a number of the version, the rate, flags and ID of each sound track, and
/// whether each frame is a key.
pub fn bink(version: u8, sounds: &[(u16, u16, u32)], frames: &[(bool, Vec<u8>)]) -> Vec<u8> {
    let extra = if version == b'k' { 4 } else { 0 };
    let start = 44 + extra + sounds.len() * 12 + (frames.len() + 1) * 4;
    let size = start + frames.iter().map(|frame| frame.1.len()).sum::<usize>();
    let largest = frames.iter().map(|frame| frame.1.len()).max();
    let count = frames.len() as u32;
    let mut out = vec![b'B', b'I', b'K', version];
    let numbers = [size as u32 - 8, count, largest.unwrap_or(0) as u32, count];
    let numbers = numbers.into_iter().chain([640, 480, 25, 1, 0x1010_0000]);
    let numbers: Vec<u32> = numbers.chain([sounds.len() as u32]).collect();
    out.extend(numbers.iter().flat_map(|number| number.to_le_bytes()));
    out.extend(vec![7; extra]);
    out.extend(sounds.iter().flat_map(|_| 9999u32.to_le_bytes()));
    for (rate, flags, _) in sounds {
        out.extend([rate.to_le_bytes(), flags.to_le_bytes()].concat());
    }
    out.extend(sounds.iter().flat_map(|sound| sound.2.to_le_bytes()));
    let mut place = start as u32;
    for (is_key, data) in frames {
        out.extend((place | u32::from(*is_key)).to_le_bytes());
        place += data.len() as u32;
    }
    out.extend(place.to_le_bytes());
    out.extend(frames.iter().flat_map(|frame| &frame.1));
    out
}

/// Smacker that is being written.
#[derive(Default)]
pub struct Smacker {
    /// As in the header.
    pub time: i32,
    pub flags: u32,
    pub sounds: [u32; 7],
    /// Whether each frame is a key, what it has, and its contents.
    pub frames: Vec<(bool, u8, Vec<u8>)>,
}

impl Smacker {
    pub const TREES: [u8; 5] = [5, 4, 3, 2, 1];

    pub fn write(&self) -> Vec<u8> {
        let count = self.frames.len() as u32 - (self.flags & 1);
        let mut out = b"SMK2".to_vec();
        let trees = [Self::TREES.len() as u32, 11, 12, 13, 14];
        let numbers = [320, 200, count, self.time as u32, self.flags];
        let numbers = numbers.into_iter().chain([0; 7]).chain(trees);
        let numbers: Vec<u32> = numbers.chain(self.sounds).chain([0]).collect();
        let mut add = |number: u32| out.extend(number.to_le_bytes());
        numbers.into_iter().for_each(&mut add);
        for (is_key, _, data) in &self.frames {
            assert!(data.len() % 4 == 0);
            add(data.len() as u32 | u32::from(*is_key));
        }
        out.extend(self.frames.iter().map(|frame| frame.1));
        out.extend(Self::TREES);
        out.extend(self.frames.iter().flat_map(|frame| &frame.2));
        out
    }
}

/// A chunk of FLIC.
pub fn flic_chunk(kind: u16, data: &[u8]) -> Vec<u8> {
    let size = 6 + data.len() as u32;
    [&size.to_le_bytes()[..], &kind.to_le_bytes(), data].concat()
}

/// A picture of FLIC with the chunks inside.
pub fn flic_picture(chunks: &[(u16, &[u8])]) -> Vec<u8> {
    let mut data = (chunks.len() as u16).to_le_bytes().to_vec();
    data.extend([0; 8]);
    for (kind, contents) in chunks {
        data.extend(flic_chunk(*kind, contents));
    }
    flic_chunk(0xf1fa, &data)
}

/// FLIC with a number that tells which kind, a number of pictures, how long they last,
/// and chunks.
pub fn flic(kind: u16, count: u16, time: u32, chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0; 128];
    for (at, number) in [(4, kind), (6, count), (8, 320), (10, 200), (12, 8)] {
        out[at..at + 2].copy_from_slice(&number.to_le_bytes());
    }
    out[16..20].copy_from_slice(&time.to_le_bytes());
    (out[38], out[40]) = (6, 5);
    out.extend(chunks.concat());
    let size = out.len() as u32;
    out[..4].copy_from_slice(&size.to_le_bytes());
    out
}

/// A chunk of IFF.
pub fn iff_chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let size = data.len() as u32;
    let mut out = [&name[..], &size.to_be_bytes(), data].concat();
    out.resize(out.len().next_multiple_of(2), 0);
    out
}

/// A frame of ANIM with a header, if there is a time, and other chunks.
pub fn anim_frame(time: Option<u32>, chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut data = b"ILBM".to_vec();
    if let Some(time) = time {
        let mut header = [0; 40];
        header[0] = 5;
        header[14..18].copy_from_slice(&time.to_be_bytes());
        data.extend(iff_chunk(b"ANHD", &header));
    }
    data.extend(chunks.concat());
    iff_chunk(b"FORM", &data)
}

/// `BMHD` for 320x200 pixels in 32 colors.
pub fn anim_header() -> Vec<u8> {
    let header = [
        1, 64, 0, 200, 0, 0, 0, 0, 5, 0, 1, 0, 0, 0, 20, 22, 1, 64, 0, 200,
    ];
    iff_chunk(b"BMHD", &header)
}

/// `SXHD` for sound with 8 bits.
pub fn anim_sound(channels: u8, sample_rate: u32) -> Vec<u8> {
    let mut header = [0; 22];
    (header[0], header[15]) = (8, channels);
    header[16..20].copy_from_slice(&sample_rate.to_be_bytes());
    iff_chunk(b"SXHD", &header)
}

pub fn anim(frames: &[Vec<u8>]) -> Vec<u8> {
    iff_chunk(b"FORM", &[&b"ANIM"[..], &frames.concat()].concat())
}

/// Videos of the PSP, with one track of video and some of sound.
pub fn psmf(stream: &ProgramStream) -> Vec<u8> {
    const START: u32 = 0x800;
    let mut out = b"PSMF0014".to_vec();
    out.extend(START.to_be_bytes());
    out.extend((stream.data.len() as u32).to_be_bytes());
    out.resize(START as usize, 0);
    out.extend(&stream.data);
    out
}

/// USM that is being written.
#[derive(Default)]
pub struct Usm {
    pub data: Vec<u8>,
}

impl Usm {
    pub const STREAM: u8 = 0;
    pub const HEADER: u8 = 1;

    /// Starts with the table of the file.
    pub fn new() -> Usm {
        let mut usm = Usm::default();
        let table = Usm::table(
            "CRIUSF_DIR_STREAM",
            &[("filesize", 0x800), ("stmid", 0x4053_4254)],
        );
        usm.chunk(b"CRID", 0, Usm::HEADER, [0, 30], &table);
        usm
    }

    /// Adds a chunk, with its time and in how many parts of a second that is.
    pub fn chunk(&mut self, id: &[u8; 4], channel: u8, part: u8, time: [u32; 2], data: &[u8]) {
        let padding = data.len().next_multiple_of(0x20) - data.len();
        self.data.extend(id);
        let size = (0x18 + data.len() + padding) as u32;
        self.data.extend(size.to_be_bytes());
        self.data
            .extend([0, 0x18, 0, padding as u8, channel, 0, 0, part]);
        self.data.extend(time[0].to_be_bytes());
        self.data.extend(time[1].to_be_bytes());
        self.data.extend([0; 8]);
        self.data.extend(data);
        self.data.resize(self.data.len() + padding, 0);
    }

    /// A table with a row. Every other value is stored as one for all rows.
    pub fn table(name: &str, values: &[(&str, u32)]) -> Vec<u8> {
        let mut columns = Vec::new();
        let mut row = Vec::new();
        let mut strings = format!("<NULL>\0{name}\0").into_bytes();
        for (index, (name, value)) in values.iter().enumerate() {
            columns.push(if index % 2 == 0 { 0x54 } else { 0x34 });
            columns.extend((strings.len() as u32).to_be_bytes());
            let place = if index % 2 == 0 {
                &mut row
            } else {
                &mut columns
            };
            place.extend(value.to_be_bytes());
            strings.extend(name.as_bytes());
            strings.push(0);
        }
        let rows = 24 + columns.len() as u32;
        let texts = rows + row.len() as u32;
        let end = texts + strings.len() as u32;
        let mut out = b"@UTF".to_vec();
        for number in [end, rows, texts, end, 7] {
            out.extend(number.to_be_bytes());
        }
        out.extend((values.len() as u16).to_be_bytes());
        out.extend((row.len() as u16).to_be_bytes());
        out.extend(1u32.to_be_bytes());
        out.extend([columns, row, strings].concat());
        out
    }

    /// Declares video with some pictures in 1001/30000 seconds each.
    pub fn video(&mut self, id: &[u8; 4], channel: u8, codec: u32, size: [u32; 2], count: u32) {
        let values = [
            ("width", size[0].next_multiple_of(16)),
            ("height", size[1].next_multiple_of(16)),
            ("mpeg_codec", codec),
            ("disp_width", size[0]),
            ("disp_height", size[1]),
            ("total_frames", count),
            ("framerate_n", 30000),
            ("framerate_d", 1001),
        ];
        let table = Usm::table("VIDEO_HDRINFO", &values);
        self.chunk(id, channel, Usm::HEADER, [0, 30], &table);
    }

    /// Adds a picture with a number.
    pub fn picture(&mut self, id: &[u8; 4], channel: u8, number: u32, data: &[u8]) {
        self.chunk(id, channel, Usm::STREAM, [number * 1001, 30000], data);
    }

    /// Declares sound.
    pub fn sound(&mut self, channel: u8, codec: u32, rate: u32, samples: u32) {
        let values = [
            ("audio_codec", codec),
            ("sampling_rate", rate),
            ("total_samples", samples),
        ];
        let table = Usm::table("AUDIO_HDRINFO", &values);
        self.chunk(b"@SFA", channel, Usm::HEADER, [0, 30], &table);
    }

    /// The header of ADX with 48000 Hz.
    pub fn adx(channels: u8, flag: u8) -> Vec<u8> {
        let mut out = vec![0x80, 0, 0, 0x1c, 3, 18, 4, channels, 0, 0, 0xbb, 0x80];
        out.extend([0, 0, 0x10, 0, 1, 0xf4, 4, flag, 0, 0, 0, 0]);
        out.resize(0x20 - 6, 0);
        out.extend(b"(c)CRI");
        out
    }

    /// The header of HCA with 48000 Hz and frames of 64 bytes.
    pub fn hca(encryption: u8) -> Vec<u8> {
        let mut out = b"HCA\0\x02\0\0\x36fmt\0\x02\0\xbb\x80\0\0\0\x10\0\0\0\0".to_vec();
        out.extend(b"comp\0\x40\x01\x0f\x01\0\x80\x80\0\0\0\0ciph\0");
        out.push(encryption);
        out.extend([0; 8]);
        out
    }

    /// Adds a subtitle, with its time and duration in milliseconds.
    pub fn subtitle(&mut self, language: u32, time: u32, duration: u32, text: &str) {
        let mut data = Vec::new();
        for number in [language, 1000, time, duration, text.len() as u32 + 2] {
            data.extend(number.to_le_bytes());
        }
        data.extend(text.as_bytes());
        data.extend([0, 0]);
        self.chunk(b"@SBT", 0, Usm::STREAM, [time, 1000], &data);
    }
}

/// NSV that is being written.
pub struct Nsv {
    pub data: Vec<u8>,
    /// The codecs, the size, the rate and how much later the sound is.
    pub sync: Vec<u8>,
}

impl Nsv {
    pub fn new(video: &[u8; 4], sound: &[u8; 4], rate: u8, delay: i16) -> Nsv {
        let mut sync = [&b"NSVs"[..], video, sound].concat();
        sync.extend([0x40, 1, 0xf0, 0, rate]);
        sync.extend(delay.to_le_bytes());
        Nsv {
            data: Vec::new(),
            sync,
        }
    }

    /// The header of a file, which has its size and duration in milliseconds.
    pub fn header(size: u32, duration: u32) -> Vec<u8> {
        let mut out = b"NSVf".to_vec();
        for number in [28, size, duration, 0, 0, 0] {
            out.extend(number.to_le_bytes());
        }
        out
    }

    pub fn chunk(&mut self, has_sync: bool, extras: &[Vec<u8>], picture: &[u8], sound: &[u8]) {
        match has_sync {
            true => self.data.extend(&self.sync),
            false => self.data.extend([0xef, 0xbe]),
        }
        let extra = extras.concat();
        let size = extra.len() + picture.len();
        self.data.push((size as u8) << 4 | extras.len() as u8);
        self.data.extend(((size >> 4) as u16).to_le_bytes());
        self.data.extend((sound.len() as u16).to_le_bytes());
        self.data.extend([&extra, picture, sound].concat());
    }

    /// Subtitles, each with a language, a text, and in pictures how much later they start
    /// and how long they last.
    pub fn subtitles(subtitles: &[(&str, &str, u16, u32)]) -> Vec<u8> {
        let mut data = Vec::new();
        for (language, text, delay, duration) in subtitles {
            let mut entry = format!("{language}\0{text}\0").into_bytes();
            entry.extend(delay.to_le_bytes());
            entry.extend(duration.to_le_bytes());
            entry.extend([50, 95, 255, 255, 255, 0, 0]);
            data.extend((entry.len() as u16).to_le_bytes());
            data.extend(entry);
        }
        [&(data.len() as u16).to_le_bytes()[..], b"SUBT", &data].concat()
    }
}

/// VIVO that is being written.
#[derive(Default)]
pub struct Vivo {
    pub data: Vec<u8>,
}

impl Vivo {
    pub fn text(&mut self, lines: &[&str]) {
        let text = format!("\r\n{}\r\n", lines.join("\r\n"));
        self.data.push(0);
        self.size(text.len());
        self.data.extend(text.as_bytes());
    }

    fn size(&mut self, size: usize) {
        self.data.push(0x80 | (size >> 7) as u8);
        self.data.push(size as u8 & 0x7f);
    }

    /// Starts a picture with the number of its unit of time.
    pub fn picture(number: u8, is_key: bool, content: u8, size: usize) -> Vec<u8> {
        let mut data = vec![content; size];
        let kind = if is_key { 0 } else { 2 };
        data[..5].copy_from_slice(&[0, 0, 0x80 | number >> 6, number << 2 | 2, 8 | kind]);
        data
    }

    /// Adds a picture, with some sound between its parts.
    pub fn video(&mut self, number: u8, picture: &[u8], sound: &[&[u8]]) {
        let mut parts = picture.chunks_exact(128);
        let mut sound = sound.iter();
        for part in &mut parts {
            self.data.push(0x10 | number & 15);
            self.data.extend(part);
            if let Some(sound) = sound.next() {
                self.sound(sound);
            }
        }
        self.data.push(0x20 | number & 15);
        self.size(parts.remainder().len());
        self.data.extend(parts.remainder());
        sound.for_each(|sound| self.sound(sound));
    }

    /// Adds a frame of one of the two codecs.
    pub fn sound(&mut self, frame: &[u8]) {
        self.data.push(if frame.len() == 40 { 0x30 } else { 0x40 });
        self.data.extend(frame);
    }
}
