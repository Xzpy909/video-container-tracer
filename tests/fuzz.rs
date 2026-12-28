//! Reads damaged versions of the clips in `tests/data`, to find panics and files
//! that take too long. Overflow is checked with
//!
//! ```sh
//! cargo test --profile fuzz --test fuzz -- --ignored --nocapture
//! ```
//!
//! `TS_ROUNDS` sets the number of files and `TS_SEED` the first one's seed. The
//! seed of a file that causes a panic is printed.

mod common;

use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use std::{env, fs, panic, thread};

use common::{
    Asf, Avi, AviIndex, Dv, Flv, Gxf, Lxf, Mxf, MxfEnd, NUT_INDEX, Nsv, Nut, Ogg, ProgramStream,
    Pva, Rm, Smacker, Stream, Ty, Usm, Vivo, Wtv, anim, anim_frame, anim_header, anim_sound,
    archive, bink, flic, flic_chunk, flic_picture, iff_chunk, media_type, mp2, mpeg2, pes,
    pes_with_extension, protected, psmf,
};
use video_container_tracer::{Codec, Error, Format, Reader};

struct Random(u64);

impl Random {
    fn new(seed: u64) -> Random {
        Random(seed.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as usize % end.max(1)
    }
}

/// The start of each clip, and streams whose contents are damaged before they
/// are put into packets.
fn clips() -> Vec<Vec<u8>> {
    let names = [
        "clip.ts",
        "mpeg2.ts",
        "clip.m2ts",
        "clip.vob",
        "mpeg1.mpg",
        "clip.avi",
        "clip.flv",
        "flash.flv",
        "clip.wmv",
        "clip.rm",
        "clip.ogv",
        "vp8.ogv",
        "clip.ogm",
        "clip.mxf",
        "clip.wtv",
        "clip.nut",
        "clip.y4m",
    ];
    let clips = names.map(|name| fs::read(format!("tests/data/{name}")).unwrap());
    clips
        .map(|clip| clip[..clip.len().min(192 * 200)].to_vec())
        .into()
}

/// All types of streams, with contents that look like something.
fn made_up(random: &mut Random) -> Vec<u8> {
    const KINDS: [u8; 21] = [
        1, 2, 3, 6, 0x0f, 0x10, 0x11, 0x1b, 0x20, 0x24, 0x33, 0x80, 0x81, 0x82, 0x83, 0x84, 0x90,
        0x92, 0xea, 0x86, 0x87,
    ];
    const OPUS: &[u8] = &[5, 4, b'O', b'p', b'u', b's', 0x7f, 2, 0x80, 6];
    const BLURAY: &[u8] = &[];
    const STARTS: [&[u8]; 16] = [
        &[0, 0, 1],
        &[0, 0, 0, 1, 0x67],
        &[0, 0, 0, 1, 0x42, 1],
        &[0, 0, 1, 0xb3],
        &[0, 0, 1, 0x20],
        &[0, 0, 1, 6],
        &[0, 0, 1, 0x0f, 0xc0],
        &[0xff, 0xf1, 0x4c, 0x80],
        &[0x56, 0xe0],
        &[0x0b, 0x77],
        &[0x7f, 0xfe, 0x80, 1],
        &[0x64, 0x58, 0x20, 0x25],
        &[0, 30, 0, 0, 0xf8, 0x72, 0x6f, 0xba],
        &[0x7f, 0xe0],
        &[0, 8, 0x31, 0x40],
        &[0x16, 0, 1, 0, 0x80, 0, 0],
    ];
    let kind = KINDS[random.below(KINDS.len())];
    let descriptors = if kind == 6 { OPUS } else { BLURAY };
    let mut stream = Stream::new(&[(kind, 0x101, descriptors), (3, 0x102, &[])]);
    for time in 0..random.below(20) as u64 {
        let mut data = Vec::new();
        for _ in 0..random.below(12) {
            data.extend(STARTS[random.below(STARTS.len())]);
            let range = [2, 256][random.below(2)];
            data.extend((0..random.below(60)).map(|_| random.below(range) as u8));
        }
        let extension = [0x71, 0x72, 0x76][random.below(3)];
        stream.add(0x101, &pes_with_extension(time * 9000, extension, &data));
        stream.add(0x102, &pes(Some(time * 9000), &mp2(0)));
    }
    if random.below(2) == 0 {
        return stream.data;
    }
    // As on a Blu-ray disc.
    let packets = stream.data.chunks(188);
    packets
        .flat_map(|packet| [&[0; 4], packet].concat())
        .collect()
}

/// Program streams, also in the sectors of a CD, and video without a container.
fn made_up_program(random: &mut Random) -> Vec<u8> {
    const STARTS: [(u8, &[u8]); 20] = [
        (0xe0, &[0, 0, 1, 0xb3, 4, 0, 0x30, 0x13, 255, 255, 0xe0, 0]),
        (0xe0, &[0, 0, 1, 0xb5, 0x14, 0x82, 0, 1, 0, 0]),
        (0xe0, &[0, 0, 1, 0, 0, 8, 0]),
        (0xe0, &[0, 0, 1, 0, 0, 16, 0]),
        (0xe0, &[0, 0, 1, 0, 0, 24, 0]),
        (0xe0, &[0, 0, 1, 0xb5, 0x8f, 0xff, 0xf3, 0x41, 0x80]),
        (0xe0, &[0, 0, 1, 1, 1, 0, 0, 1]),
        (0xe1, &[0, 0, 0, 1, 0x67, 66]),
        (0xc0, &[0xff, 0xfd, 0x14, 0xc0]),
        (0xc1, &[0xff, 0xf1, 0x4c, 0x80]),
        (0xbd, &[0x80, 1, 0, 1, 0x0b, 0x77]),
        (0xbd, &[0x88, 1, 0, 1, 0x7f, 0xfe, 0x80, 1]),
        (0xbd, &[0xa0, 1, 0, 4, 0, 1, 0x80]),
        (0xbd, &[0xa1, 1, 0, 9, 0, 0x92, 0x80]),
        (0xbd, &[0x20, 0, 9]),
        (0xbd, &[0x70, 0, 0]),
        (0xbd, &[0x70, 0, 0x81]),
        (0xbd, &[0, 0, 9]),
        (0xbd, &[0x10, 2, 44]),
        (0xbc, &[0xe0, 255, 0, 0, 0, 4, 0x1b, 0xe1, 0, 0]),
    ];
    let mut stream = match random.below(2) {
        0 => ProgramStream::default(),
        _ => ProgramStream::mpeg_1(),
    };
    let is_video = random.below(4) == 0;
    let mut time = 0;
    for _ in 0..=random.below(60) {
        let (id, start) = STARTS[random.below(if is_video { 7 } else { STARTS.len() })];
        let mut data = start.to_vec();
        let range = [2, 256][random.below(2)];
        data.extend((0..random.below(60)).map(|_| random.below(range) as u8));
        if is_video {
            stream.data.extend(data);
            continue;
        }
        time = [time + 3600, time + 3600, time + 3600, 0, 1 << 32][random.below(5)];
        if random.below(2) == 0 {
            stream.pack(time);
        }
        let shown = (random.below(2) == 0).then_some(time + 9000);
        stream.packet(id, shown, &data);
    }
    if random.below(4) > 0 {
        return stream.data;
    }
    let sector = |part: &[u8]| {
        let mut sector = vec![0xff; 24];
        (sector[0], sector[11], sector[15], sector[18]) = (0, 0, 2, 0x62);
        sector.extend(part);
        sector.resize(2352, 0);
        sector
    };
    stream.data.chunks(2324).flat_map(sector).collect()
}

/// AVI with all kinds of streams and indexes.
fn made_up_avi(random: &mut Random) -> Vec<u8> {
    const FOURCCS: [&[u8; 4]; 9] = [
        b"DX50", b"DIV3", b"H264", b"avc1", b"MPG2", b"WMV3", b"DXSB", b"MJPG", b"????",
    ];
    const TAGS: [u16; 6] = [1, 0x55, 0xff, 0x2000, 0x2001, 2];
    const STARTS: [&[u8]; 9] = [
        &[0, 0, 1, 0xb6, 0x10],
        &[0, 0, 1, 0xb6, 0x90],
        &[0, 0, 1, 0x20, 0, 0x84],
        &[0, 0, 0, 1, 0x67, 66],
        &[0, 0, 1, 0, 0, 8],
        &[0xff, 0xfd, 0x14, 0xc0],
        &[0x0b, 0x77],
        b"[00:00:01.000-00:00:02.500]",
        b"GAB2\0\x02\0\x02\0\0\0a\0\x04\0\x01\0\0\0",
    ];
    let mut avi = Avi::default();
    let count = 1 + random.below(3);
    for _ in 0..count {
        let config = [1, 66, 0, 10, 0xff, 0xe1, 0, 1, 0x67, 1, 0, 1, 0x68];
        match random.below(5) {
            0 | 1 => avi.video(FOURCCS[random.below(FOURCCS.len())], &config),
            2 => avi.stream(b"txts", [1, 25], 0, &[]),
            _ => {
                let mut format = TAGS[random.below(TAGS.len())].to_le_bytes().to_vec();
                format.extend([1, 0, 0x40, 0x1f, 0, 0, 0x80, 0x3e, 0, 0, 2, 0, 16, 0]);
                let size = random.below(3) as u32;
                avi.stream(b"auds", [1, 25 << (size * 5)], size, &format);
            }
        }
    }
    for _ in 0..random.below(60) {
        let mut data = Vec::new();
        for _ in 0..random.below(4) {
            data.extend(STARTS[random.below(STARTS.len())]);
            data.extend((0..random.below(60)).map(|_| random.below(256) as u8));
        }
        let id = [b'0', b'0' + random.below(count) as u8, b'd', b'c'];
        avi.add(&id, &data, random.below(4) == 0);
    }
    let indexes = [
        AviIndex::None,
        AviIndex::Old,
        AviIndex::OldAbsolute,
        AviIndex::OpenDml,
    ];
    avi.write(indexes[random.below(4)])
}

/// FLV with all kinds of tags.
fn made_up_flv(random: &mut Random) -> Vec<u8> {
    const AVC: &[u8] = &[
        0x17, 0, 0, 0, 0, 1, 66, 0, 10, 0xff, 0xe1, 0, 2, 0x67, 1, 1, 0, 1, 0x68,
    ];
    const STARTS: [(u8, &[u8]); 28] = [
        (9, AVC),
        (9, &[0x17, 1, 0, 0, 80, 0, 0, 0, 9, 0x65]),
        (9, &[0x27, 1, 0xff, 0xff, 0xf0, 0, 0, 0, 5, 0x41]),
        (9, &[0x1c, 0]),
        (9, &[0x12, 0, 0, 0x80, 0, 0x20, 0x18, 0]),
        (9, &[0x13, 0x30, 64, 0x20, 48]),
        (9, &[0x14, 0x21, 0x10, 0x46, 3, 4, 3, 4]),
        (9, &[0x15, 0x21, 0, 0, 9, 0x10, 0x46, 3, 4, 3, 4]),
        (9, b"\x90hvc1"),
        (9, b"\x91hvc1\0\0\x50\0\0\0\x04"),
        (9, b"\x90vvc1\xff\0\x3f\xff\x01\x02\x33\0\x40\x22\x01"),
        (9, b"\xa3vvc1\0\0\0\x04"),
        (9, b"\x97\x02\x01\x02\x03\x01av01"),
        (9, b"\x96\x21av01\x01\0\0\x09"),
        (9, b"\x91vp08\0\0\0\x9d\x01\x2a"),
        (8, &[0xaf, 0, 0x11, 0x90]),
        (8, &[0xaf, 1]),
        (8, &[0x2f, 0xff, 0xfb, 0x14, 0xc0]),
        (8, &[0x3e]),
        (8, &[0x1f, 0x80]),
        (8, &[0x6e]),
        (8, &[0xbf]),
        (8, b"\x90fLaC"),
        (8, b"\x91fLaC\xff\xf8\x79"),
        (8, b"\x95\x11Opus\x02\0\0\x09"),
        (8, b"\x91ac-3\x0b\x77"),
        (18, b"\x02\0\x0aonTextData\x03\0\x04text\x02\0\x09"),
        (18, b"\x02\0\x0aonMetaData\x08\0\0\0\x02\0\x05width\0"),
    ];
    let mut flv = Flv::default();
    // Few types in a file, so that they go together.
    let kinds: Vec<_> = (0..=random.below(6))
        .map(|_| random.below(STARTS.len()))
        .collect();
    let mut time = 0;
    for _ in 0..=random.below(80) {
        let (kind, start) = STARTS[kinds[random.below(kinds.len())]];
        let encrypted = [0, 0, 0, 0, 0, 0, 0, 0x20][random.below(8)];
        let range = [2, 256][random.below(2)];
        let rest = (0..random.below(60)).map(|_| random.below(range) as u8);
        let data: Vec<_> = start.iter().copied().chain(rest).collect();
        time = [time + 40, time + 40, time + 40, 0, i32::MAX - 40, i32::MIN][random.below(6)];
        flv.tag(kind | encrypted, time, &data);
        time = time.min(i32::MAX - 40);
    }
    flv.data
}

/// ASF with all kinds of streams.
fn made_up_asf(random: &mut Random) -> Vec<u8> {
    const FOURCCS: [&[u8; 4]; 7] = [
        b"WMV2", b"WMV3", b"WVC1", b"MP4S", b"H264", b"MPG2", b"????",
    ];
    const TAGS: [u16; 6] = [1, 0x55, 0x161, 0xff, 0x2000, 0x2001];
    const STARTS: [&[u8]; 7] = [
        &[0, 0, 1, 0xb6, 0x90],
        &[0, 0, 1, 0x0d, 0x80],
        &[0, 0, 0, 1, 0x67, 66],
        &[0, 0, 0, 3, 0x65, 1, 2],
        &[0xff, 0xfd, 0x14, 0xc0],
        &[0x0b, 0x77],
        &[0, 0, 1, 0x0f, 0xca, 0, 1, 0xf0, 0x17, 0xff],
    ];
    let mut asf = Asf::default();
    let count = 1 + random.below(3);
    for number in 1..=count as u16 {
        let config: [&[u8]; 3] = [
            &[0x4e, 0x29, 0x1a, 0xf3],
            &[0, 0, 0, 1, 0x0f, 0xca, 0, 1, 0xf0, 0x17, 0xff],
            &[1, 66, 0, 10, 0xff, 0xe1, 0, 1, 0x67, 1, 0, 1, 0x68],
        ];
        if random.below(2) == 0 {
            let fourcc = FOURCCS[random.below(FOURCCS.len())];
            asf.video(number, fourcc, config[random.below(3)]);
        } else {
            let mixed: [&[u8]; 2] = [&[], &[3, 4, 0, 2, 0, 1, 0, 0]];
            let tag = TAGS[random.below(TAGS.len())];
            asf.sound(number, tag, 1, mixed[random.below(2)]);
        }
    }
    let mut time = 0;
    for number in 0..=random.below(80) {
        let mut data = STARTS[random.below(STARTS.len())].to_vec();
        data.extend((0..random.below(300)).map(|_| random.below(256) as u8));
        time = [time + 40, time + 40, time + 40, 0, u32::MAX / 2][random.below(5)];
        let stream = (1 + random.below(count) as u8) | [0, 128][random.below(2)];
        asf.add(stream, number as u8, time, &data);
    }
    if random.below(2) == 0 {
        let step = random.below(2000) as u64;
        let entries = (0..random.below(9)).map(|_| random.below(100) as u32);
        asf.index = Some((step, entries.collect()));
    }
    asf.is_broadcast = random.below(4) == 0;
    asf.write(random.below(4000) as u64)
}

/// RealMedia with all kinds of streams, and files with only sound.
fn made_up_rm(random: &mut Random) -> Vec<u8> {
    const FOURCCS: [&[u8; 4]; 5] = [b"RV10", b"RV20", b"RV30", b"RV40", b"????"];
    const SOUNDS: [(&[u8; 4], &[u8; 4], [u16; 3]); 10] = [
        (b"cook", b"genr", [4, 60, 20]),
        (b"atrc", b"genr", [3, 40, 20]),
        (b"sipr", b"sipr", [6, 232, 29]),
        (b"28_8", b"Int4", [4, 76, 38]),
        (b"lpcJ", b"Int0", [1, 40, 20]),
        (b"dnet", b"Int0", [1, 40, 0]),
        (b"raac", b"vbrs", [1, 40, 0]),
        (b"racp", b"vbrf", [1, 40, 0]),
        (b"????", b"genr", [2, 40, 20]),
        (b"????", b"????", [0, 0, 0]),
    ];
    const STARTS: [&[u8]; 9] = [
        &[0x40, 1],
        &[0x40, 1, 0x60, 0, 0, 0],
        &[0xc0, 0x40, 30, 0x40, 90, 1],
        &[0, 1, 0, 0, 0, 90, 0x40, 0, 1],
        &[0, 2, 0x40, 90, 0x40, 30, 1],
        &[0x80, 3, 0x40, 90, 0x40, 30, 1],
        &[0, 0x20, 0, 10, 0, 20],
        &[0x77, 0x0b, 0, 0, 0x40, 0x14],
        &[],
    ];
    let sound = |random: &mut Random| {
        let (fourcc, order, sizes) = SOUNDS[random.below(SOUNDS.len())];
        Rm::sound(fourcc, order, sizes, &[2, 0x15, 0x90, 0, 1, 0, 0, 20])
    };
    if random.below(6) == 0 {
        let mut data = sound(random);
        data.extend((0..random.below(3000)).map(|_| random.below(256) as u8));
        return data;
    }
    let mut rm = Rm::default();
    let count = 1 + random.below(3);
    for number in 0..count as u16 {
        let is_video = random.below(2) == 0;
        let header = |random: &mut Random| match is_video {
            true => Rm::video(FOURCCS[random.below(FOURCCS.len())]),
            false => sound(random),
        };
        let contents = match random.below(3) {
            0 => {
                let headers = [header(random), header(random)];
                Rm::several(&[0, 0, 1, 1], &headers)
            }
            _ => header(random),
        };
        let kinds = ["video/x-pn-realvideo", "audio/x-pn-realaudio", "event/x"];
        rm.stream(number, kinds[random.below(kinds.len())], &contents);
    }
    let mut time = 0;
    for _ in 0..=random.below(80) {
        let mut data = STARTS[random.below(STARTS.len())].to_vec();
        data.extend((0..random.below(100)).map(|_| random.below(256) as u8));
        time = [time + 40, time + 40, time + 40, 0, u32::MAX - 40][random.below(5)];
        let stream = random.below(count) as u16;
        match random.below(16) {
            0 => rm.part(),
            index if index < 6 => rm.add_with_rule(stream, time, random.below(5) as u16, &data),
            _ => rm.add(stream, time, random.below(4) == 0, &data),
        }
        time = time.min(u32::MAX - 40);
    }
    rm.write()
}

/// Ogg with all kinds of streams, some of which start late or again.
fn made_up_ogg(random: &mut Random) -> Vec<u8> {
    const STARTS: [&[u8]; 14] = [
        b"BBCD\0\0\0\0\x0f\0\0\0\0\xf4\x60",
        b"KW-DIRAC\0\0\0\x19\0\0\0\x01",
        b"OVP80\x01\x01\0\0\x40\0\x30\0\0\x01\0\0\x01\0\0\0\x19\0\0\0\x01",
        b"OpusHead\x01\x01\x38\x01\x80\xbb\0\0\0\0\0",
        b"\x7fFLAC\x01\0\0\x01fLaC\0\0\0\x22\x10\0\x10\0\0\0\0\0\0\0\x0b\xb8\x02\xf0",
        b"fishead\0",
        b"fisbone\0\x04\0\0\0\x01\0\0\0Language: de\r\n",
        b"\x03vorbis\0\0\0\0\x01\0\0\0\x0b\0\0\0LANGUAGE=en",
        b"\xf8\xff\xfe",
        b"\xff\xf8\xca\x18",
        b"\x08\0\0\x01\xb6\x10",
        b"\xc8\x01\x02\x03\xff\xfd\x14\xc0",
        b"\0\0\0\x01\xb6\x90\x48\x01",
        b"\0\x05\0\0\0\0\0\0\0\x09\0\0\0\0\0\0\0",
    ];
    let first = |random: &mut Random| {
        let time = [1, 10_000, 400_000, 10_000_000, u64::MAX / 2][random.below(5)];
        let units = [1, 48000, u64::MAX / 10_000_000][random.below(3)];
        let format = [2, 0, 0, 0, 48, 0, 0, 0];
        match random.below(8) {
            0 => Ogg::theora(),
            1 => Ogg::kate("en", random.below(4) as u8),
            2 => Ogg::ogm("video", b"XVID", time, units, &format),
            3 => Ogg::ogm("audio", b"0055", time, units, &format),
            4 => Ogg::ogm("audio", b"2000", time, units, &format),
            5 => Ogg::ogm("text", &[0; 4], time, units, &format),
            _ => STARTS[random.below(6)].to_vec(),
        }
    };
    let mut ogg = Ogg::default();
    let count = 1 + random.below(4) as u32;
    for serial in 0..count {
        let mut packet = first(random);
        packet.resize(packet.len() + random.below(2) * 40, 0);
        ogg.page(serial, Ogg::FIRST, 0, &[&packet]);
    }
    let shift = [0, 6, 31, 32][random.below(4)];
    let mut time = 0i64;
    for _ in 0..random.below(80) {
        let serial = random.below(count as usize + 1) as u32;
        if random.below(20) == 0 {
            let packet = first(random);
            ogg.page(serial, Ogg::FIRST, 0, &[&packet]);
            continue;
        }
        let mut data = Vec::new();
        let mut sizes = Vec::new();
        for _ in 0..random.below(4) {
            let mut packet = STARTS[random.below(STARTS.len())].to_vec();
            packet.extend((0..random.below(300)).map(|_| random.below(256) as u8));
            sizes.resize(sizes.len() + packet.len() / 255, 255);
            sizes.push((packet.len() % 255) as u8);
            data.extend(packet);
        }
        time = [time + 1, time + 1, time + 960, 0, i64::MAX, i64::MIN, -1][random.below(7)];
        let flags = [0, 0, 0, Ogg::REST, Ogg::LAST][random.below(5)];
        let position = time.checked_shl(shift).unwrap_or(0);
        ogg.part(serial, flags, position, &sizes, &data);
        if random.below(20) == 0 {
            ogg.lose(0);
        }
        time = time.clamp(0, 1 << 40);
    }
    ogg.data
}

fn made_up_mxf(random: &mut Random) -> Vec<u8> {
    const VIDEO: [[u8; 8]; 12] = [
        [4, 1, 2, 2, 1, 1, 0x11, 0],
        [4, 1, 2, 2, 1, 0x20, 1, 0],
        [4, 1, 2, 2, 1, 0x31, 0x11, 1],
        [4, 1, 2, 2, 1, 0x32, 0x21, 1],
        [4, 1, 2, 2, 2, 1, 2, 0],
        [4, 1, 2, 2, 3, 1, 1, 0],
        [4, 1, 2, 2, 3, 6, 3, 0],
        [4, 1, 2, 2, 4, 6, 0, 0],
        [4, 1, 2, 2, 0x71, 1, 0, 0],
        [4, 1, 2, 1, 1, 2, 1, 1],
        [0x0e, 4, 2, 1, 2, 4, 1, 0],
        [0; 8],
    ];
    const SOUND: [[u8; 8]; 6] = [
        Mxf::WAVE,
        [0x0d, 1, 3, 1, 2, 1, 1, 1],
        [0x0d, 1, 3, 1, 2, 4, 0x40, 1],
        [0x0d, 1, 3, 1, 2, 0x0a, 1, 0],
        [0x0d, 1, 3, 1, 2, 0x16, 1, 0],
        [0; 8],
    ];
    const STARTS: [&[u8]; 8] = [
        &[0, 0, 1, 0xb6, 0x10],
        &[0, 0, 0, 1, 0x67, 66],
        &[0, 0, 0, 1, 0x65, 0x88],
        &[0xff, 0x4f, 0xff, 0x51, 0, 4, 0, 0, 0xff, 0x90, 0, 10],
        &[0, 0, 0, 40, b'i', b'c', b'p', b'f'],
        &[0, 0, 2, 0x80, 1],
        &[6, 0x0e, 0x2b, 0x34, 1, 2, 1, 1, 0x0d, 1, 3, 1, 0x15],
        &[0xff, 0xfd, 0x14, 0xc0],
    ];
    let mut mxf = Mxf::default();
    let is_clip = random.below(3) == 0;
    let numbers = match random.below(3) {
        0 => [[5, 1, 1, 1], [6, 1, 0x10, 1]],
        _ => [Mxf::PICTURE, Mxf::SOUND],
    };
    let container = [Mxf::MPEG2, Mxf::MPEG2_CLIP][usize::from(is_clip)];
    if random.below(4) > 0 {
        mxf.video(numbers[0], container, VIDEO[random.below(VIDEO.len())]);
    }
    if random.below(4) > 0 {
        let sound = SOUND[random.below(SOUND.len())];
        mxf.sound(
            numbers[1],
            sound,
            random.below(10) as u8,
            random.below(34) as u8,
        );
    }
    for track in &mut mxf.tracks {
        track.name = "Moonforge";
        track.language = ["", "de", "x"][random.below(3)];
        track.rate = [[25, 1], [30000, 1001], [48000, 1], [0, 0]][random.below(4)];
    }
    let has_system = random.below(3) > 0;
    let mut clips = [Vec::new(), Vec::new()];
    for _ in 0..random.below(24) {
        let shift = [0, 1, -2, -1][random.below(4)];
        let at = mxf.contents.len() as u64;
        match has_system {
            true => mxf.unit(shift, [0, 0x80][random.below(2)]),
            false => mxf.index.push((shift, 0x80, at)),
        }
        for (number, clip) in numbers.into_iter().zip(&mut clips) {
            let mut data = Vec::new();
            for _ in 0..random.below(4) {
                match random.below(2) {
                    0 => data.extend(picture(random)),
                    _ => data.extend(STARTS[random.below(STARTS.len())]),
                }
                data.extend((0..random.below(80)).map(|_| random.below(256) as u8));
            }
            match is_clip {
                true => clip.extend(data),
                false => mxf.add(number, &data),
            }
        }
    }
    if is_clip {
        for (number, clip) in numbers.into_iter().zip(&clips) {
            mxf.add(number, clip);
        }
    }
    if random.below(4) == 0 {
        mxf.index.clear();
    }
    if random.below(4) == 0 {
        mxf.unit_size = random.below(400) as u32;
    }
    if random.below(4) == 0 {
        mxf.split = Some(random.below(mxf.contents.len()));
    }
    mxf.shown = (random.below(4) as u64, random.below(30) as u64);
    mxf.write([MxfEnd::Complete, MxfEnd::NoList, MxfEnd::Cut][random.below(3)])
}

/// A few frames of DV, on their own or in AVI. These files are large.
fn made_up_dv(random: &mut Random) -> Vec<u8> {
    let dv = some_dv(random);
    let mut avi = Avi::default();
    avi.stream([b"iavs", b"vids"][random.below(2)], [1, 25], 0, &[0; 32]);
    let mut data = Vec::new();
    for number in 0..=random.below(3) as u8 {
        let is_silent = random.below(2) == 0;
        let level = |_, _, sample: usize| if is_silent { 0 } else { sample as i16 };
        let mut frame = dv.frame(number, level);
        if random.below(4) == 0 {
            // Another header, with other sound.
            frame[..480].fill(random.below(256) as u8);
        }
        avi.add(b"00dc", &frame, true);
        data.extend(frame);
    }
    match random.below(2) {
        0 => data,
        _ => avi.write([AviIndex::None, AviIndex::Old, AviIndex::OpenDml][random.below(3)]),
    }
}

fn some_dv(random: &mut Random) -> Dv {
    let is_50 = random.below(2) == 0;
    let rate = random.below(3);
    let samples = [[1602, 1471, 1067], [1920, 1764, 1280]][usize::from(is_50)][rate];
    Dv {
        is_50,
        channels: [1, 1, 1, 2, 4][random.below(5)],
        is_wide: false,
        rate: rate as u8,
        has_12_bits: rate == 2,
        samples,
    }
}

/// A picture of any kind, or something else.
/// A recording of TiVo, PVA, or an encrypted file of TiVo.
fn made_up_recording(random: &mut Random) -> Vec<u8> {
    let kind = random.below(8);
    if kind == 0 {
        let stream = made_up_program(random);
        return protected(random.below(4) == 0, &stream);
    }
    let mut ty = Ty::default();
    let mut pva = Pva::default();
    if random.below(4) > 0 {
        ty.master();
    }
    let mut time = 90_000 * random.below(100_000) as u64;
    let id = [0xc0, 0xc0, 0xbd][random.below(3)];
    for number in 0..1 + random.below(60) {
        time += 3600;
        match random.below(30) {
            0 => time = 90_000 * random.below(100_000) as u64,
            1 => ty.end_chunk(),
            2 => ty.record(random.below(16) as u8, 0xc0, &mp2(1)[..random.below(20)]),
            3 => ty.record(
                random.below(16) as u8,
                0xe0,
                &[0, 0, 1, 0xe0, 0, 0, 0x80, 0x80],
            ),
            _ => {}
        }
        let size = 20 + random.below(500);
        let picture = mpeg2(['I', 'P', 'B'][random.below(3)], number as u16, 101);
        ty.captions(1 + random.below(2) as u8, [random.below(256) as u8, 0x20]);
        ty.video(time, &picture);
        pva.video(time, &picture, size);
        ty.sound(if id == 0xbd { 9 } else { 3 }, id, time, &mp2(number as u8));
        pva.sound(id, time, &mp2(number as u8), size);
    }
    ty.end_chunk();
    match kind {
        1..=3 => pva.data,
        4 => {
            let half = ty.data.len() / 2;
            archive(&[("a.ty", &ty.data[..half]), ("b.ty", &ty.data[half..])])
        }
        _ => ty.data,
    }
}

fn picture(random: &mut Random) -> Vec<u8> {
    let kind = ['I', 'P', 'B', 'B'][random.below(4)];
    let mut data = mpeg2(kind, random.below(1024) as u16, random.below(200));
    if random.below(8) == 0 {
        data.fill(random.below(256) as u8);
    }
    data
}

fn made_up_gxf(random: &mut Random) -> Vec<u8> {
    const KINDS: [u8; 14] = [4, 7, 8, 9, 10, 11, 12, 14, 15, 17, 20, 22, 23, 99];
    let mut gxf = Gxf::default();
    let count = 1 + random.below(3);
    let kinds: Vec<_> = (0..count)
        .map(|_| KINDS[random.below(KINDS.len())])
        .collect();
    let rate = [
        (0x50, random.below(10) as u32),
        (0x52, random.below(3) as u32),
    ];
    let list = (0..)
        .zip(&kinds)
        .map(|(number, &kind)| (kind, number, &rate[..]));
    let list: Vec<_> = list.collect();
    gxf.map(&list[random.below(2)..]);
    let mut time = 0;
    for _ in 0..random.below(40) {
        let number = random.below(count);
        time = [time + 1, time + 2, time + 2, 0, u32::MAX - 2000][random.below(5)];
        match kinds[number] {
            12 | 20 | 22 | 23 => gxf.mpeg(number as u8, time, &picture(random)),
            kind => {
                let size = random.below(3000);
                let last = size / 2;
                let details = random.below(last) << 16 | last;
                gxf.media(kind, number as u8, time, details as u32, &vec![1; size]);
            }
        }
        time = time.min(u32::MAX - 2000);
        if random.below(20) == 0 {
            gxf.map(&list);
        }
    }
    gxf.data
}

fn made_up_lxf(random: &mut Random) -> Vec<u8> {
    let mut lxf = Lxf::new(random.below(2) as u32);
    let codec = random.below(11) as u32;
    let bits = [16, 20, 24, 32, 7][random.below(5)];
    let units = [0, 1, 2, 28_800, u64::MAX][random.below(5)];
    let mut time = 0u64;
    for _ in 0..random.below(40) {
        let next = time.wrapping_add(units);
        time = [next, next, next, 0, u64::MAX / 2][random.below(5)];
        if random.below(2) == 0 {
            let kind = random.below(4) as u32;
            lxf.video(codec, time, units, kind, &picture(random));
        } else {
            let channel = vec![random.below(256) as u8; random.below(400)];
            let channels = vec![&channel[..]; 1 + random.below(16)];
            lxf.sound(bits, time, units, &channels);
        }
    }
    lxf.data
}

/// Types of streams in WTV and DVR-MS: the major type, the subtype, and what follows.
fn windows_type(random: &mut Random) -> Vec<u8> {
    const END: &str = "-0000-0010-8000-00AA00389B71";
    const MPEG_2: &str = "-DB46-11CF-B4D1-00805F6CBBEA";
    const TYPES: [(&str, &str, &str, &str); 11] = [
        ("73646976", END, "E06D8026", MPEG_2),
        ("73646976", END, "34363248", END),
        ("73646976", END, "33564D57", END),
        ("73647561", END, "E06D802B", MPEG_2),
        ("73647561", END, "E06D802C", MPEG_2),
        ("73647561", END, "00000001", END),
        ("73647561", END, "000000FF", END),
        (
            "E06D8020",
            MPEG_2,
            "34FFCBC3",
            "-D5B3-4171-9002-D4C60301697F",
        ),
        (
            "B88B8A89",
            "-B049-4C80-ADCF-5898985E22C1",
            "F72A76E3",
            "-EB0A-11D0-ACE4-0000C0CC16BA",
        ),
        (
            "B88B8A89",
            "-B049-4C80-ADCF-5898985E22C1",
            "F52ADDAA",
            "-36F0-43F5-95EA-6D866484262A",
        ),
        ("455F176C", MPEG_2, "E06D8026", MPEG_2),
    ];
    let (kind, kind_end, subtype, end) = TYPES[random.below(TYPES.len())];
    let wave = [
        0x50, 0, 2, 0, 0x80, 0xbb, 0, 0, 0, 0, 0, 0, 4, 0, 16, 0, 2, 0, 0x11, 0x90,
    ];
    media_type(
        &format!("{kind}{kind_end}"),
        &format!("{subtype}{end}"),
        "05589F81-C356-11CE-BF01-00AA0055595A",
        &wave[..random.below(21)],
    )
}

/// Parts of streams with their times, for `add`.
fn windows_parts(random: &mut Random, mut add: impl FnMut(&mut Random, (i64, i64, u32), &[u8])) {
    let mut time = 0;
    for _ in 0..random.below(80) {
        let data = match random.below(6) {
            0 | 1 => picture(random),
            2 => mp2(random.below(256) as u8).repeat(1 + random.below(30)),
            3 => vec![
                0x20,
                0,
                0x0f,
                0x10,
                0,
                1,
                0,
                random.below(4) as u8,
                1,
                2,
                0xff,
            ],
            4 => [
                &[0x15; 2],
                &vec![random.below(256) as u8; random.below(3200)][..],
            ]
            .concat(),
            _ => vec![random.below(256) as u8; random.below(300)],
        };
        let next = time + 400_000;
        time = [next, next, next, next, 0, 1 << 55][random.below(6)];
        let flags = [0, 0x80, 0x100][random.below(3)];
        let start = [time, time, -1, i64::MAX][random.below(4)];
        add(random, (start, start.wrapping_add(300_000), flags), &data);
    }
}

fn made_up_wtv(random: &mut Random) -> Vec<u8> {
    const DETAILS: [(&str, usize); 6] = [
        ("E292666D-9C02-448D-AA8D-781A93FDC395", 12),
        ("501CBFBE-B849-42CE-9BE9-3DB869FB82B3", 8),
        ("4BD4E1C4-90A1-4109-8236-27F00E7DCC5B", 12),
        ("5DCEC048-D0B9-4163-872C-4F32223BE88A", 8),
        ("9599D950-5F33-4617-AF7C-1E54B510DAA3", 8),
        (Wtv::PROTECTION, 8),
    ];
    let mut wtv = Wtv::default();
    let count = 1 + random.below(4);
    for stream in 0..count as u32 {
        wtv.stream(stream, &windows_type(random));
    }
    windows_parts(random, |random, times, data| {
        let stream = random.below(count) as u32;
        wtv.add(stream, times, data);
        match random.below(30) {
            0 => wtv.stream(stream, &windows_type(random)),
            1 => {
                let (kind, start) = DETAILS[random.below(DETAILS.len())];
                let data: Vec<u8> = (0..12).map(|_| random.below(256) as u8).collect();
                wtv.detail(kind, stream, start, &data);
            }
            _ => {}
        }
    });
    if random.below(4) == 0 {
        wtv.attribute("WM/WMRVContentProtected", 3, &[1, 0, 0, 0]);
    }
    wtv.is_large = random.below(4) == 0;
    wtv.write()
}

fn made_up_dvr_ms(random: &mut Random) -> Vec<u8> {
    let mut asf = Asf::default();
    let count = 1 + random.below(3);
    for number in 1..=count as u16 {
        match random.below(3) {
            0 => asf.video(number, b"DVR ", &[]),
            _ => asf.binary(number, &windows_type(random)),
        }
        asf.has_recorded_times(number);
    }
    let mut object = 0u8;
    windows_parts(random, |random, times, data| {
        let stream = 1 + random.below(count) as u8;
        asf.record(stream, object, times, data);
        object = object.wrapping_add(1);
    });
    asf.write(0)
}

fn made_up_nut(random: &mut Random) -> Vec<u8> {
    const TAGS: [(u8, &[u8]); 10] = [
        (0, b"H264"),
        (0, b"XVID"),
        (0, b"HEVC"),
        (0, b"MJPG"),
        (1, b"PSD\x10"),
        (1, b"\0\x20"),
        (1, b"fLaC"),
        (1, b"\xac\xf1\0\0"),
        (2, b"DVBS"),
        (3, b"UTF8"),
    ];
    let count = 1 + random.below(4);
    let flags = [None, Some(0), Some(1), Some(2)][random.below(4)];
    let mut nut = Nut::new(count, flags);
    let headers = |random: &mut Random, nut: &mut Nut| {
        for number in 0..count as u8 {
            let (class, tag) = TAGS[random.below(TAGS.len())];
            let mut config = vec![1, 66, 0, 10, 0xff, 0xe1, 0, 2, 0x67, 7, 1, 0, 1, 0x68];
            config.truncate(random.below(20));
            let size = [[64, 48], [8000, 2], [0, 0], [1 << 40, 1 << 20]][random.below(4)];
            if random.below(8) > 0 {
                nut.stream(number, class, tag, &config, size);
                nut.info(number, &[("Language", "en"), ("Title", "Calypso")]);
            }
        }
    };
    headers(random, &mut nut);
    let mut time = [0, 1000, 1 << 55][random.below(3)];
    for _ in 0..random.below(120) {
        time += [0, 0, 40, 100, 3000][random.below(5)];
        match random.below(12) {
            0 | 1 => nut.sync(time),
            2 if random.below(4) == 0 => {
                nut.data.extend([0; 30]);
                nut.data.extend(b"nut/multimedia container\0");
                headers(random, &mut nut);
            }
            3 if random.below(4) == 0 => nut.block(NUT_INDEX, &vec![0; random.below(6000)]),
            _ => {
                let is_unknown = random.below(20) == 0;
                let stream = random.below(count + usize::from(is_unknown)) as u8;
                let mut data = vec![0, 0, 1];
                data.extend((0..random.below(600)).map(|_| random.below(256) as u8));
                if random.below(4) == 0 {
                    // What is next to a frame, and maybe the size of a unit.
                    data.splice(0..3, [0, 0, 1, 0, 0, 0, 40]);
                }
                let mut flags = u64::from(random.below(3) > 0) * Nut::KEY;
                flags |= [0, Nut::CHECKSUM, Nut::SIDE_DATA][random.below(3)];
                if data.starts_with(&[0, 0, 1]) && random.below(2) == 0 {
                    flags |= Nut::ELIDED;
                }
                let shown = time + [0, 0, 80][random.below(3)];
                match random.below(4) {
                    0 => nut.coded_frame(stream, shown % (1 << Nut::BITS), flags, &data),
                    _ => nut.frame(stream, shown, flags, &data),
                }
            }
        }
    }
    nut.data
}

fn made_up_y4m(random: &mut Random) -> Vec<u8> {
    let layouts = ["420", "422p10", "mono", "444alpha", "411", "foo"];
    let (width, height) = (random.below(20), random.below(20));
    let layout = layouts[random.below(layouts.len())];
    let rate = ["25:1", "0:0", "1:4294967295", "4294967295:1"][random.below(4)];
    let mut data = format!("YUV4MPEG2 W{width} H{height} F{rate} C{layout}\n").into_bytes();
    let size = width * height * [1, 2, 3][random.below(3)];
    let is_equal = random.below(2) == 0;
    for number in 0..random.below(60) {
        data.extend(match random.below(4) {
            0 if !is_equal => &b"FRAME Ip XFRAME\n"[..],
            _ => b"FRAME\n",
        });
        data.resize(data.len() + size, number as u8);
    }
    data
}

/// Contents with their size before them, which can be wrong.
fn sized(random: &mut Random, added: usize) -> Vec<u8> {
    let data = vec![random.below(256) as u8; random.below(60)];
    let size = [data.len() + added, random.below(1000)][usize::from(random.below(20) == 0)];
    [&(size as u32).to_le_bytes(), &data[..]].concat()
}

fn made_up_bink(random: &mut Random) -> Vec<u8> {
    let sounds: Vec<(u16, u16, u32)> = (0..random.below(4) as u32)
        .map(|id| (random.below(48_001) as u16, random.below(65536) as u16, id))
        .collect();
    let frames: Vec<(bool, Vec<u8>)> = (0..random.below(60))
        .map(|_| {
            let mut data: Vec<u8> = sounds.iter().flat_map(|_| sized(random, 0)).collect();
            data.extend(vec![1; random.below(50)]);
            (random.below(4) == 0, data)
        })
        .collect();
    bink(b"bik"[random.below(3)], &sounds, &frames)
}

fn made_up_smacker(random: &mut Random) -> Vec<u8> {
    let mut smacker = Smacker {
        time: [0, 40, -4000, i32::MIN, i32::MAX][random.below(5)],
        flags: random.below(8) as u32 & !1,
        ..Smacker::default()
    };
    for sound in &mut smacker.sounds {
        if random.below(3) == 0 {
            *sound = ((random.below(256) << 24) | random.below(48_000)) as u32;
        }
    }
    for _ in 0..random.below(60) {
        let has = [random.below(256), random.below(8)][random.below(2)] as u8;
        let mut data = Vec::new();
        if has & 1 != 0 {
            let size = 1 + random.below(20);
            data.push(size as u8);
            data.extend((1..size * 4).map(|_| random.below(256) as u8));
        }
        for sound in 1..8 {
            if has >> sound & 1 != 0 {
                data.extend(sized(random, 4));
            }
        }
        data.resize(data.len().next_multiple_of(4) + random.below(5) * 4, 7);
        smacker.frames.push((random.below(4) == 0, has, data));
    }
    smacker.write()
}

fn made_up_flic(random: &mut Random) -> Vec<u8> {
    let mut colors = vec![1, 0, 0, 0];
    colors.resize(4 + 768, 1);
    let mut chunks = Vec::new();
    for _ in 0..1 + random.below(40) {
        let data = vec![random.below(256) as u8; random.below(80)];
        let mut chunk = match random.below(5) {
            0 => flic_picture(&[(4, &colors), (15, &data)]),
            1 | 2 => flic_picture(&[(7, &data)]),
            3 => flic_chunk(0xf100, &data),
            _ => {
                let chunk = flic_chunk(0xaaaa, &data);
                [&chunk[..], &[0; 16]].concat()
            }
        };
        if random.below(10) == 0 {
            chunk[random.below(2)] = random.below(256) as u8;
        }
        chunks.push(chunk);
    }
    let kind = [0xaf11, 0xaf12, 0xaf44][random.below(3)];
    let count = chunks.len() as u16;
    let mut data = flic(kind, count - 1, random.below(3) as u32 * 40, &chunks);
    if random.below(4) == 0 {
        data.drain(12..128);
    }
    data
}

fn made_up_anim(random: &mut Random) -> Vec<u8> {
    const NAMES: [&[u8; 4]; 8] = [
        b"BODY", b"CMAP", b"DLTA", b"DLTA", b"SBDY", b"SBDY", b"DPAN", b"ANSQ",
    ];
    let mut frames = Vec::new();
    for number in 0..1 + random.below(40) {
        let mut chunks = Vec::new();
        if number == 0 {
            let rate = [0, 11025, u32::MAX][random.below(3)];
            chunks.extend([anim_header(), anim_sound(random.below(3) as u8, rate)]);
        }
        for _ in 0..random.below(5) {
            let data = vec![random.below(5) as u8; random.below(80)];
            chunks.push(iff_chunk(NAMES[random.below(8)], &data));
        }
        let time = [None, Some(0), Some(6), Some(u32::MAX)][random.below(4)];
        frames.push(anim_frame(time, &chunks));
        if random.below(20) == 0 {
            let size = random.below(3000) as u32;
            let last = frames.last_mut().unwrap();
            last[4..8].copy_from_slice(&size.to_be_bytes());
        }
    }
    anim(&frames)
}

fn made_up_animation(random: &mut Random) -> Vec<u8> {
    match random.below(4) {
        0 => made_up_bink(random),
        1 => made_up_smacker(random),
        2 => made_up_flic(random),
        _ => made_up_anim(random),
    }
}

/// Videos of the PSP.
fn made_up_psmf(random: &mut Random) -> Vec<u8> {
    const STARTS: [(u8, &[u8]); 6] = [
        (0xe0, &[0, 0, 0, 1, 0x67, 66]),
        (0xe0, &[0, 0, 0, 1, 0x65, 0x88]),
        (0xe0, &[0, 0, 1, 0x41, 0x9a]),
        (0xbd, &[0, 0, 0, 0, 0x0f, 0xd0, 0x28, 2, 0, 0, 0, 0]),
        (0xbd, &[0, 0, 0, 9]),
        (0xbd, &[0x40, 0, 0, 0]),
    ];
    let mut stream = ProgramStream::default();
    let mut time = 0;
    for _ in 0..=random.below(60) {
        let (id, start) = STARTS[random.below(STARTS.len())];
        let mut data = start.to_vec();
        data.extend((0..random.below(60)).map(|_| random.below(256) as u8));
        time = [time + 3003, time + 3003, time + 3003, 0, 1 << 32][random.below(5)];
        stream.pack(time);
        let shown = (random.below(4) == 0).then_some(time + 9000);
        stream.packet(id, shown, &data);
    }
    psmf(&stream)
}

fn made_up_usm(random: &mut Random) -> Vec<u8> {
    const STARTS: [&[u8]; 8] = [
        &[0, 0, 1, 0, 0, 8, 0, 0, 0, 1, 1],
        &[0, 0, 1, 0, 0, 24, 0, 0, 0, 1, 1],
        &[0, 0, 0, 1, 0x67, 66],
        &[0, 0, 0, 1, 0x65, 0x88],
        &[5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x82],
        &[0x80, 1, 0, 14],
        &[0xff, 0xff, 1],
        &[1, 2, 3, 4],
    ];
    let mut usm = Usm::new();
    let codecs = [1, 5, 9, 2];
    usm.video(
        b"@SFV",
        0,
        codecs[random.below(4)],
        [160, 90],
        random.below(99) as u32,
    );
    if random.below(2) == 0 {
        usm.video(b"@ALP", 0, codecs[random.below(4)], [160, 90], 0);
    }
    for channel in 0..random.below(3) as u8 {
        let rate = [48000, 0, u32::MAX][random.below(3)];
        usm.sound(
            channel,
            [2, 4, 7][random.below(3)],
            rate,
            random.below(9999) as u32,
        );
        let header = match random.below(3) {
            0 => Usm::hca([0, 1, 56][random.below(3)]),
            _ => Usm::adx(1 + random.below(3) as u8, 0),
        };
        usm.chunk(b"@SFA", channel, Usm::STREAM, [0, 30], &header);
    }
    let mut time = 0;
    for _ in 0..random.below(80) {
        let mut data = STARTS[random.below(STARTS.len())].to_vec();
        let range = [32, 256][random.below(2)];
        data.extend((0..random.below(900)).map(|_| random.below(range) as u8));
        time = [time + 1, time + 1, time + 1, 0, u32::MAX - 1][random.below(5)];
        let rate = [30, 30, 30, 0, 1][random.below(5)];
        let id = [b"@SFV", b"@SFA", b"@SFA", b"@ALP", b"@SBT", b"@CUE"][random.below(6)];
        match random.below(9) {
            0 => usm.subtitle(random.below(300) as u32, time, 9, "Calypso"),
            part => {
                let part = if part == 1 { 2 } else { Usm::STREAM };
                usm.chunk(id, random.below(2) as u8, part, [time, rate], &data);
            }
        }
        time = time.min(1 << 31);
    }
    usm.data
}

fn made_up_nsv(random: &mut Random) -> Vec<u8> {
    const VIDEO: [&[u8; 4]; 7] = [
        b"VP31", b"VP50", b"VP61", b"XVID", b"H264", b"RGB3", b"NONE",
    ];
    const SOUND: [&[u8; 4]; 6] = [b"MP3 ", b"AAC ", b"PCM ", b"SPX ", b"AAV ", b"NONE"];
    let mut nsv = Nsv::new(b"VP61", b"MP3 ", 30, 0);
    if random.below(2) == 0 {
        nsv.data = Nsv::header(random.below(3000) as u32, random.below(3000) as u32);
    }
    for number in 0..=random.below(80) {
        if number == 0 || random.below(20) == 0 {
            let codecs = [VIDEO[random.below(7)], SOUND[random.below(6)]];
            let rate = random.below(256) as u8;
            nsv.sync = Nsv::new(codecs[0], codecs[1], rate, random.below(1 << 16) as i16).sync;
        }
        let mut extras = Vec::new();
        if random.below(9) == 0 {
            let delay = random.below(1 << 16) as u16;
            extras.push(Nsv::subtitles(&[("ENG", "Calypso", delay, u32::MAX)]));
            extras.push(Nsv::subtitles(&[(["", "DEU"][random.below(2)], "", 0, 0)]));
        }
        let start: [&[u8]; 4] = [&[0, 0, 1, 0xb6, 0x90], &[0, 0, 1, 0xb6, 0x10], &[0x36], &[]];
        let mut picture = start[random.below(4)].to_vec();
        picture.extend((0..random.below(90)).map(|_| random.below(256) as u8));
        let sound = match random.below(4) {
            0 => vec![16, 2, 0x44, 0xac, 1, 2, 3],
            1 => Vec::new(),
            _ => mp2(0),
        };
        nsv.chunk(
            number == 0 || random.below(9) == 0,
            &extras,
            &picture,
            &sound,
        );
        if random.below(20) == 0 {
            nsv.data.extend([1, 2, 3, 4]);
        }
    }
    nsv.data
}

fn made_up_vivo(random: &mut Random) -> Vec<u8> {
    let mut vivo = Vivo::default();
    let version = ["Version:Vivo/1.00", "Version:Vivo/2.00"][random.below(2)];
    let kind = ["TimestampType:relative", "TimestampType:absolute"][random.below(2)];
    let unit = ["TimeUnitNumerator:4294967295", "TimeUnitNumerator:1000"][random.below(2)];
    vivo.text(&[version, kind, unit, "TimeUnitDenominator:30", "Length:9999"]);
    for _ in 0..random.below(80) {
        let number = random.below(256) as u8;
        let picture = Vivo::picture(number, random.below(4) == 0, number, 5 + random.below(300));
        let sound: [&[&[u8]]; 3] = [&[], &[&[1; 40]], &[&[1; 24], &[2; 24]]];
        vivo.video(number, &picture, sound[random.below(3)]);
        if random.below(20) == 0 {
            vivo.data.extend([0x82, number, 5, 1]);
        }
    }
    vivo.data
}

fn damage(random: &mut Random, data: &mut Vec<u8>) {
    let end = match random.below(3) {
        0 => data.len().min(1000),
        _ => data.len(),
    };
    let at = random.below(end);
    let count = random.below(400).min(data.len() - at);
    match random.below(12) {
        0 => data.truncate(at),
        1 => drop(data.drain(at..at + count)),
        2 => {
            let from = random.below(data.len() - count);
            let part = data[from..from + count].to_vec();
            data.splice(at..at, part);
        }
        3 => data[at..at + count.min(8)].fill(255),
        4 => data[at..at + count].fill(0),
        // A whole packet is gone.
        5 => drop(data.drain(at / 188 * 188..(at / 188 * 188 + 188).min(data.len()))),
        6 | 7 => data[at] = random.below(256) as u8,
        _ => data[at] ^= 1 << random.below(8),
    }
    if data.is_empty() {
        data.push(0);
    }
}

/// Makes the checksums of all pages of Ogg right.
fn sign_pages(data: &mut [u8]) {
    let mut at = 0;
    while at + 27 < data.len() {
        let count = usize::from(data[at + 26]);
        let sizes = data[at + 27..].iter().take(count);
        let size = 27 + count + sizes.map(|&size| usize::from(size)).sum::<usize>();
        if data[at..].starts_with(b"OggS") && at + size <= data.len() {
            Ogg::sign(&mut data[at..at + size]);
            at += size;
        } else {
            at += 1;
        }
    }
}

/// Makes the checksums of all headers of LXF right.
fn sign_headers(data: &mut [u8]) {
    for at in 0..data.len().saturating_sub(72) {
        if data[at..].starts_with(b"LEITCH\0\0") {
            let size = if data[at + 8] == 0 { 60 } else { 72 };
            Lxf::sign(&mut data[at..at + size]);
        }
    }
}

fn read_some(random: &mut Random, data: Vec<u8>) {
    let size = data.len();
    let mut reader = match Reader::open(Cursor::new(data)) {
        Ok(reader) => reader,
        Err(Error::Io(error)) => panic!("{error}"),
        Err(_) => return,
    };
    for _ in 0..3 {
        let mut total = 0;
        while let Some(packet) = reader.next_packet().unwrap() {
            assert!(packet.track < reader.tracks().len());
            assert!(!packet.data.is_empty());
            // Samples of 20 bits become larger.
            let track = &reader.tracks()[packet.track];
            let is_pcm = track.codec() == Codec::Pcm;
            // Smacker has the whole palette in each packet.
            let is_smacker = track.codec() == Codec::SmackerVideo;
            let added = if is_smacker { 769 } else { 0 };
            total += (packet.data.len() - added) * if is_pcm { 5 } else { 6 };
        }
        // Every byte is only used once. Start codes can be longer than what was
        // there before.
        // The main header of NUT can have 1 KB that is left out from each frame.
        if reader.format() != Format::Nut {
            assert!(total <= size * 6 * 4);
        }
        if random.below(2) == 0 {
            reader.select(&[random.below(reader.tracks().len())]);
        }
        reader.seek(random.below(2500) as i64 * 1_000_000).unwrap();
    }
}

fn round(seed: u64, clips: &[Vec<u8>]) -> Duration {
    let mut random = Random::new(seed);
    let mut data = match random.below(21 * clips.len()) {
        index if index < clips.len() => clips[index].clone(),
        index if index < 2 * clips.len() => made_up_program(&mut random),
        index if index < 3 * clips.len() => made_up_avi(&mut random),
        index if index < 4 * clips.len() => made_up_flv(&mut random),
        index if index < 5 * clips.len() => made_up_asf(&mut random),
        index if index < 6 * clips.len() => made_up_rm(&mut random),
        index if index < 7 * clips.len() => made_up_ogg(&mut random),
        index if index < 8 * clips.len() => made_up(&mut random),
        index if index < 9 * clips.len() => made_up_gxf(&mut random),
        index if index < 10 * clips.len() => made_up_mxf(&mut random),
        index if index < 11 * clips.len() => made_up_wtv(&mut random),
        index if index < 12 * clips.len() => made_up_dvr_ms(&mut random),
        index if index < 13 * clips.len() => made_up_recording(&mut random),
        index if index < 14 * clips.len() => made_up_nut(&mut random),
        index if index < 15 * clips.len() => made_up_y4m(&mut random),
        index if index < 16 * clips.len() => made_up_animation(&mut random),
        index if index < 17 * clips.len() => made_up_psmf(&mut random),
        index if index < 18 * clips.len() => made_up_usm(&mut random),
        index if index < 19 * clips.len() => made_up_nsv(&mut random),
        index if index < 20 * clips.len() => made_up_vivo(&mut random),
        // Larger than the others.
        index if index % 8 == 0 => made_up_dv(&mut random),
        _ => made_up_lxf(&mut random),
    };
    for _ in 0..random.below(8) {
        damage(&mut random, &mut data);
    }
    // Pages with a wrong checksum are mostly left out.
    if data.starts_with(b"OggS") && random.below(4) > 0 {
        sign_pages(&mut data);
    }
    if data.starts_with(b"LEITCH") && random.below(4) > 0 {
        sign_headers(&mut data);
    }
    let start = Instant::now();
    let result = panic::catch_unwind(move || read_some(&mut random, data));
    if let Err(error) = result {
        eprintln!("seed {seed}");
        panic::resume_unwind(error);
    }
    start.elapsed()
}

#[test]
fn a_few_damaged_files() {
    let clips = clips();
    for seed in 0..500 {
        round(seed, &clips);
    }
}

#[test]
#[ignore = "takes long"]
fn many_damaged_files() {
    let setting = |name| env::var(name).ok().map(|value| value.parse().unwrap());
    let rounds: u64 = setting("TS_ROUNDS").unwrap_or(1_000_000);
    let first: u64 = setting("TS_SEED").unwrap_or(0);
    let clips = clips();
    let next = AtomicU64::new(first);
    let slowest = thread::scope(|scope| {
        let work = || {
            let mut slowest = (Duration::ZERO, 0);
            loop {
                let seed = next.fetch_add(1, Ordering::Relaxed);
                if seed >= first + rounds {
                    return slowest;
                }
                slowest = slowest.max((round(seed, &clips), seed));
            }
        };
        let count = thread::available_parallelism().map_or(1, |count| count.get());
        let threads: Vec<_> = (0..count).map(|_| scope.spawn(work)).collect();
        let results = threads.into_iter().map(|thread| thread.join().unwrap());
        results.max().unwrap()
    });
    println!("slowest: {:?} (seed {})", slowest.0, slowest.1);
    assert!(slowest.0 < Duration::from_secs(1), "too slow");
}
