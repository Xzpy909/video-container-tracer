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

use common::{Avi, AviIndex, ProgramStream, Stream, mp2, pes, pes_with_extension};
use video_container_tracer::{Codec, Error, Reader};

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
            total += packet.data.len() * if is_pcm { 5 } else { 6 };
        }
        // Every byte is only used once. Start codes can be longer than what was
        // there before.
        assert!(total <= size * 6 * 4);
        if random.below(2) == 0 {
            reader.select(&[random.below(reader.tracks().len())]);
        }
        reader.seek(random.below(2500) as i64 * 1_000_000).unwrap();
    }
}

fn round(seed: u64, clips: &[Vec<u8>]) -> Duration {
    let mut random = Random::new(seed);
    let mut data = match random.below(4 * clips.len()) {
        index if index < clips.len() => clips[index].clone(),
        index if index < 2 * clips.len() => made_up_program(&mut random),
        index if index < 3 * clips.len() => made_up_avi(&mut random),
        _ => made_up(&mut random),
    };
    for _ in 0..random.below(8) {
        damage(&mut random, &mut data);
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
