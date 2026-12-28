//! An MXF file of FFmpeg, and files made by hand for what it does not write.

mod common;

use std::fs;

use common::{File, Mxf, MxfEnd, crc32, mpeg2, open, packets};
use video_container_tracer::{Codec, Format, Packet, TrackKind};

const MS: i64 = 1_000_000;
/// The label for the coding of MPEG-2.
const LONG_GOP: [u8; 8] = [4, 1, 2, 2, 1, 1, 0x11, 0];
/// Decoding can start here.
const KEY: u8 = 0x80;

fn picture(kind: char, order: u16) -> Vec<u8> {
    mpeg2(kind, order, 8)
}

fn of_track(packets: &[Packet], track: usize) -> Vec<&Packet> {
    let packets = packets.iter().filter(|packet| packet.track == track);
    packets.collect()
}

fn times(packets: &[Packet], track: usize) -> Vec<i64> {
    let packets = of_track(packets, track).into_iter();
    packets.map(|packet| packet.time.unwrap() / MS).collect()
}

#[test]
fn clip_of_ffmpeg() {
    let data = fs::read("tests/data/clip.mxf").unwrap();
    assert_eq!(Format::detect(&data[..2048]), Some(Format::Mxf));
    let mut reader = open(data);
    assert_eq!(reader.format(), Format::Mxf);
    assert_eq!(reader.duration(), Some(600 * MS));
    let codecs: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    assert_eq!(codecs, [Codec::Mpeg2Video, Codec::Pcm, Codec::Pcm]);
    let info = reader.tracks()[0].video().unwrap();
    assert_eq!((info.width, info.height), (64, 48));
    assert_eq!(info.pixel_aspect, Some((4, 3)));
    let info = reader.tracks()[2].audio().unwrap();
    assert_eq!((info.sample_rate, info.channels), (48000, 1));
    let pcm = info.pcm.unwrap();
    assert!(pcm.bits == 16 && !pcm.is_big_endian);

    let list = fs::read_to_string("tests/data/clip.mxf.packets").unwrap();
    let all = packets(&mut reader);
    assert_eq!(all.len(), list.lines().count());
    for (track, rate) in [(0, 25), (1, 48000), (2, 48000)] {
        let start = format!("{track} ");
        let lines = list.lines().filter(|line| line.starts_with(&start));
        for (packet, line) in of_track(&all, track).into_iter().zip(lines) {
            let fields: Vec<&str> = line.split(' ').collect();
            let time = fields[1].parse::<i64>().unwrap() * 1_000_000_000 / rate;
            assert_eq!(packet.time, Some(time), "{line}");
            assert_eq!(packet.data.len().to_string(), fields[3], "{line}");
            assert_eq!(packet.is_key, fields[4].starts_with('K'), "{line}");
            assert_eq!(format!("{:08x}", crc32(&packet.data)), fields[5], "{line}");
            assert!(!packet.is_damaged);
        }
    }
}

/// I B B P as they are shown, twice, with sound.
fn example() -> Mxf {
    let mut mxf = Mxf::default();
    mxf.video(Mxf::PICTURE, Mxf::MPEG2, LONG_GOP);
    mxf.sound(Mxf::SOUND, Mxf::WAVE, 1, 16);
    for group in 0..2 {
        let pictures = [
            ('I', 0, 0, KEY),
            ('P', 3, 1, 0),
            ('B', 1, 1, 0),
            ('B', 2, -2, 0),
        ];
        for (number, (kind, order, shift, flags)) in (0..).zip(pictures) {
            mxf.unit(shift, flags);
            mxf.add(Mxf::PICTURE, &picture(kind, order));
            mxf.add(Mxf::SOUND, &[group * 4 + number; 3840]);
        }
    }
    mxf.shown = (0, 8);
    mxf
}

const TIMES: [i64; 8] = [0, 120, 40, 80, 160, 280, 200, 240];

#[test]
fn tracks_and_times() {
    let mut mxf = example();
    mxf.tracks[0].name = "Moonforge";
    mxf.tracks[1].language = "fr-CA";
    let mut reader = open(mxf.write(MxfEnd::Complete));
    assert_eq!(reader.duration(), Some(320 * MS));
    let [video, sound] = reader.tracks() else {
        panic!("wrong number of tracks");
    };
    assert_eq!((video.id(), sound.id()), (2, 3));
    assert_eq!((video.name(), sound.name()), (Some("Moonforge"), None));
    assert_eq!((video.language(), sound.language()), (None, Some("fre")));
    assert_eq!(video.label().unwrap()[8..], LONG_GOP);
    let info = video.video().unwrap();
    assert_eq!((info.width, info.height), (720, 576));
    assert_eq!(info.pixel_aspect, Some((64, 45)));

    let all = packets(&mut reader);
    assert_eq!(times(&all, 0), TIMES);
    assert_eq!(times(&all, 1), [0, 40, 80, 120, 160, 200, 240, 280]);
    let keys: Vec<_> = of_track(&all, 0)
        .iter()
        .map(|packet| packet.is_key)
        .collect();
    assert_eq!(keys, [true, false, false, false, true, false, false, false]);
    assert_eq!(of_track(&all, 0)[1].decode_time, Some(0));
    assert_eq!(of_track(&all, 0)[5].data, picture('P', 3));
    assert_eq!(of_track(&all, 1)[5].data, [5; 3840]);
    assert_eq!(of_track(&all, 1)[5].duration, Some(40 * MS));
}

#[test]
fn incomplete_files() {
    let mut mxf = example();
    let expected = packets(&mut open(mxf.write(MxfEnd::Complete)));
    let is_same = |mxf: &Mxf, end| {
        let mut reader = open(mxf.write(end));
        assert_eq!(reader.duration(), Some(320 * MS), "{end:?}");
        let all = packets(&mut reader);
        assert_eq!(all.len(), expected.len());
        for (ours, expected) in all.iter().zip(&expected) {
            assert_eq!(ours.data, expected.data);
            assert_eq!((ours.time, ours.is_key), (expected.time, expected.is_key));
        }
        // Without the index, the units have to be found.
        for time in [-50, 0, 90, 150, 170, 900] {
            reader.seek(time * MS).unwrap();
            let start = if time < 160 { 0 } else { 160 };
            // A picture waits for the B-frames after it.
            let rest = packets(&mut reader);
            assert_eq!(times(&rest, 0)[0], start, "{time}");
            assert_eq!(times(&rest, 1)[0], start, "{time}");
        }
    };
    is_same(&mxf, MxfEnd::NoList);
    is_same(&mxf, MxfEnd::Cut);
    // Two partitions with contents.
    mxf.split = Some(mxf.index[3].2 as usize);
    for end in [MxfEnd::Complete, MxfEnd::NoList, MxfEnd::Cut] {
        is_same(&mxf, end);
    }
    mxf.index.clear();
    is_same(&mxf, MxfEnd::Complete);

    // The last sound is not whole.
    let mut data = mxf.write(MxfEnd::Cut);
    data.truncate(data.len() - 1000);
    let all = packets(&mut open(data));
    let sound = of_track(&all, 1);
    assert_eq!(sound[7].data.len(), 2840);
    assert!(sound[7].is_damaged && !sound[6].is_damaged);
}

#[test]
fn damage() {
    let mxf = example();
    let mut data = mxf.write(MxfEnd::Complete);
    let whole = packets(&mut open(data.clone()));
    // The key of the second picture.
    let at = of_track(&whole, 0)[1].offset as usize;
    data[at..at + 4].fill(0);
    let all = packets(&mut open(data));
    assert_eq!(all.len(), 15);
    assert_eq!(times(&all, 1), [0, 40, 80, 120, 160, 200, 240, 280]);
    assert_eq!(times(&all, 0).len(), 7);
}

#[test]
fn something_before_the_start() {
    let data = example().write(MxfEnd::Complete);
    let data = [&b"Calypso"[..], &data].concat();
    assert_eq!(Format::detect(&data), Some(Format::Mxf));
    let all = packets(&mut open(data));
    assert_eq!(times(&all, 0), TIMES);
}

#[test]
fn start_of_what_is_shown() {
    // Programs that cut a file can leave pictures before the cut.
    let mut mxf = example();
    mxf.shown = (4, 3);
    let mut reader = open(mxf.write(MxfEnd::Complete));
    assert_eq!(reader.duration(), Some(120 * MS));
    let all = packets(&mut reader);
    assert_eq!(times(&all, 1), [-160, -120, -80, -40, 0, 40, 80, 120]);
    reader.seek(0).unwrap();
    let first = reader.next_packet().unwrap().unwrap();
    assert_eq!((first.time, first.is_key), (Some(0), true));
}

/// All pictures together in one part.
fn clip_wrapped() -> Mxf {
    let mut mxf = Mxf::default();
    mxf.video(Mxf::CLIP_PICTURE, Mxf::MPEG2_CLIP, LONG_GOP);
    let mut data = Vec::new();
    for (kind, order) in [('I', 0), ('P', 3), ('B', 1), ('B', 2)].repeat(2) {
        mxf.index.push((0, 0, data.len() as u64));
        data.extend(picture(kind, order));
    }
    mxf.add(Mxf::CLIP_PICTURE, &data);
    mxf.shown = (0, 8);
    mxf
}

#[test]
fn everything_together() {
    let check = |mut reader: File| {
        let all = packets(&mut reader);
        assert_eq!(times(&all, 0), TIMES);
        assert_eq!(all[4].data, picture('I', 0));
        reader.seek(170 * MS).unwrap();
        assert_eq!(reader.next_packet().unwrap().unwrap(), all[4]);
    };
    let mut mxf = clip_wrapped();
    check(open(mxf.write(MxfEnd::Complete)));
    // The pictures have to be found.
    mxf.index.clear();
    check(open(mxf.write(MxfEnd::Complete)));
}

#[test]
fn sound_together() {
    let mut mxf = Mxf::default();
    let wave = [0x0d, 1, 3, 1, 2, 6, 2, 0];
    mxf.sound([0x16, 1, 2, 1], wave, 2, 24);
    let data: Vec<u8> = (0..48000 * 6 / 10).map(|at| (at / 11520) as u8).collect();
    mxf.add([0x16, 1, 2, 1], &data);
    mxf.unit_size = 11520;
    mxf.index = vec![(0, 0, 0); 3];
    let mut reader = open(mxf.write(MxfEnd::Complete));
    assert_eq!(reader.duration(), Some(100 * MS));
    let all = packets(&mut reader);
    assert_eq!(times(&all, 0), [0, 40, 80]);
    let sizes: Vec<_> = all.iter().map(|packet| packet.data.len()).collect();
    assert_eq!(sizes, [11520, 11520, 5760]);
    assert!(all.iter().all(|packet| !packet.is_damaged));
    assert_eq!(all[2].duration, Some(20 * MS));
    reader.seek(45 * MS).unwrap();
    assert_eq!(reader.next_packet().unwrap().unwrap(), all[1]);
}

#[test]
fn sound_of_d10() {
    // 8 channels in the frames of AES3, of which 2 are used.
    let mut mxf = Mxf::default();
    let number = [6, 1, 0x10, 1];
    mxf.video(
        [5, 1, 1, 1],
        [0x0d, 1, 3, 1, 2, 1, 1, 1],
        [4, 1, 2, 2, 1, 2, 1, 1],
    );
    mxf.sound(number, [0x0d, 1, 3, 1, 2, 1, 1, 1], 2, 16);
    for unit in 0..3 {
        mxf.unit(0, KEY);
        mxf.add([5, 1, 1, 1], &picture('I', 0));
        let mut data = vec![0, 0x80, 7, 3];
        for sample in 0..1920u32 {
            for channel in 0..8 {
                let value = sample << 4 | channel | unit << 14;
                data.extend((value << 12 | channel).to_le_bytes());
            }
        }
        mxf.add(number, &data);
    }
    let mut reader = open(mxf.write(MxfEnd::Complete));
    let all = packets(&mut reader);
    assert_eq!(times(&all, 0), [0, 40, 80]);
    let sound = of_track(&all, 1);
    assert_eq!(sound.len(), 3);
    let samples = sound[1].data.chunks(2);
    let samples: Vec<_> = samples
        .map(|two| u16::from_le_bytes([two[0], two[1]]))
        .collect();
    assert_eq!(samples.len(), 3840);
    assert_eq!(samples[..4], [0x4000, 0x4001, 0x4010, 0x4011]);
    assert_eq!(sound[1].duration, Some(40 * MS));
}

#[test]
fn intra_without_parameter_sets() {
    let mut mxf = Mxf::default();
    let coding = [4, 1, 2, 2, 1, 0x32, 0x21, 2];
    mxf.video(Mxf::PICTURE, [0x0d, 1, 3, 1, 2, 0x10, 0x60, 1], coding);
    let height = &mut mxf.tracks[0].descriptor.1[3].1;
    *height = 540u32.to_be_bytes().to_vec();
    let picture = [0, 0, 0, 1, 9, 0x10, 0, 0, 0, 1, 0x65, 0x88, 0x80, 0x12];
    for _ in 0..2 {
        mxf.unit(0, KEY);
        mxf.add(Mxf::PICTURE, &picture);
    }
    let mut reader = open(mxf.write(MxfEnd::Complete));
    let track = &reader.tracks()[0];
    assert_eq!(track.codec(), Codec::H264);
    let info = track.video().unwrap();
    assert_eq!((info.width, info.height), (1440, 1080));
    assert_eq!(info.pixel_aspect, Some((4, 3)));
    assert!(
        track
            .config()
            .unwrap()
            .starts_with(&[0, 0, 0, 1, 0x67, 110])
    );
    let all = packets(&mut reader);
    assert!(
        all.iter()
            .all(|packet| packet.is_key && packet.data == picture)
    );

    // Some cameras write them once.
    let sets = [
        0, 0, 0, 1, 0x67, 110, 16, 40, 0x80, 0, 0, 0, 1, 0x68, 0xee, 0x80,
    ];
    let with_sets = [&sets, &picture[..]].concat();
    for (second, config) in [(&picture[..], Some(&sets[..])), (&with_sets, None)] {
        mxf.contents.clear();
        mxf.index.clear();
        for data in [&with_sets, second] {
            mxf.unit(0, KEY);
            mxf.add(Mxf::PICTURE, data);
        }
        let reader = open(mxf.write(MxfEnd::Complete));
        assert_eq!(reader.tracks()[0].config(), config);
    }
}

#[test]
fn encrypted() {
    // The original key is inside, after two other values.
    let mut mxf = Mxf::default();
    mxf.video(Mxf::PICTURE, [0x0d, 1, 3, 1, 2, 0x0b, 1, 0], LONG_GOP);
    mxf.sound(Mxf::SOUND, Mxf::WAVE, 1, 16);
    for _ in 0..2 {
        let key = [
            &[6, 0x0e, 0x2b, 0x34, 1, 2, 1, 1, 0x0d, 1, 3, 1],
            &Mxf::PICTURE[..],
        ]
        .concat();
        let start = [&[16][..], &[7; 16], &[8, 0, 0, 0, 0, 0, 0, 0, 0, 16], &key].concat();
        let data = [&start, &[0x5a; 100][..]].concat();
        let kind = [2, 4, 1, 7, 0x0d, 1, 3, 1, 2, 0x7e, 1, 0];
        mxf.contents.extend(Mxf::klv(kind, &data));
        mxf.add(Mxf::SOUND, &[1; 3840]);
    }
    let mut reader = open(mxf.write(MxfEnd::Complete));
    let is_encrypted: Vec<_> = reader.tracks().iter().map(|t| t.is_encrypted()).collect();
    assert_eq!(is_encrypted, [true, false]);
    let all = packets(&mut reader);
    assert_eq!((times(&all, 0).len(), times(&all, 1)), (0, vec![0, 40]));
}

#[test]
fn subtitles_and_data() {
    let mut mxf = Mxf::default();
    let text = [0x17, 1, 0x0b, 1];
    let container = (0x3004, Mxf::label([0x0d, 1, 3, 1, 2, 0x13, 1, 1]));
    mxf.track(3, text, 0x64, &[container]);
    mxf.tracks[0].language = "de";
    mxf.add(text, b"<tt>Whiplash</tt>");
    mxf.shown = (0, 100);
    let mut reader = open(mxf.write(MxfEnd::Complete));
    let track = &reader.tracks()[0];
    assert_eq!(
        (track.kind(), track.codec()),
        (TrackKind::Subtitle, Codec::SubtitleFile)
    );
    assert_eq!(track.language(), Some("ger"));
    let all = packets(&mut reader);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].data, b"<tt>Whiplash</tt>");
}
