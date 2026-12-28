//! AVI files made by hand, for what FFmpeg does not write.

mod common;

use common::{Avi, AviIndex, open, packets};
use video_container_tracer::{Codec, Error, Format, Packet, Reader, TrackKind};

const INDEXES: [AviIndex; 4] = [
    AviIndex::None,
    AviIndex::Old,
    AviIndex::OldAbsolute,
    AviIndex::OpenDml,
];

const MS: i64 = 1_000_000;

fn times(packets: &[Packet], track: usize) -> Vec<i64> {
    let packets = packets.iter().filter(|packet| packet.track == track);
    packets.map(|packet| packet.time.unwrap() / MS).collect()
}

/// A picture of MPEG-4 Part 2, of type I, P or B.
fn picture(kind: char, content: u8) -> Vec<u8> {
    let kind = "IPB".find(kind).unwrap() as u8;
    vec![0, 0, 1, 0xb6, kind << 6 | 0x10, 0x60, content]
}

/// `[hh:mm:ss.mmm-hh:mm:ss.mmm]` and something else.
fn subtitle(start: i64, end: i64) -> Vec<u8> {
    let time = |ms: i64| {
        let (hours, minutes) = (ms / 3_600_000, ms / 60_000 % 60);
        format!(
            "{hours:02}:{minutes:02}:{:02}.{:03}",
            ms / 1000 % 60,
            ms % 1000
        )
    };
    let mut data = format!("[{}-{}]", time(start), time(end)).into_bytes();
    data.extend([64, 0, 32, 0, 1, 2, 3]);
    data
}

/// 20 seconds of DivX 3 with a key every second, and sound.
fn simple() -> Avi {
    let mut avi = Avi::default();
    avi.video(b"DIV3", &[]);
    avi.pcm();
    for number in 0..500 {
        let is_key = number % 25 == 0;
        let first = if is_key { 0 } else { 0x40 };
        avi.add(b"00dc", &[first, number as u8, 1], is_key);
        avi.add(b"01wb", &[number as u8; 640], true);
    }
    avi
}

#[test]
fn all_kinds_of_index() {
    let avi = simple();
    let mut all: Option<Vec<Packet>> = None;
    for index in INDEXES {
        let data = avi.write(index);
        assert_eq!(Format::detect(&data[..2048]), Some(Format::Avi));
        let mut reader = open(data);
        assert_eq!(reader.format(), Format::Avi);
        assert_eq!(reader.duration(), Some(20_000 * MS));
        let codecs: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
        assert_eq!(codecs, [Codec::MsMpeg4V3, Codec::Pcm]);
        assert_eq!(reader.tracks()[0].fourcc(), Some(*b"DIV3"));
        let mut found = packets(&mut reader);
        assert_eq!(
            times(&found, 0),
            (0..500).map(|n| n * 40).collect::<Vec<_>>()
        );
        assert_eq!(times(&found, 1), times(&found, 0));
        assert!(found.iter().all(|packet| packet.duration == Some(40 * MS)));
        for time in [-5, 0, 999, 1000, 1001, 7777, 19_999, 30_000] {
            reader.seek(time * MS).unwrap();
            let rest = packets(&mut reader);
            let key = time.clamp(0, 19_000) / 1000 * 1000;
            assert_eq!(times(&rest, 0)[0], key, "{index:?}");
            assert_eq!(times(&rest, 1)[0], key, "{index:?}");
            assert_eq!(rest.len() as i64, (20_000 - key) / 20);
        }
        // Only the places are different.
        found.iter_mut().for_each(|packet| packet.offset = 0);
        assert!(all.get_or_insert(found.clone()) == &found, "{index:?}");
    }
}

#[test]
fn seeking_in_sound() {
    let mut reader = open(simple().write(AviIndex::Old));
    reader.select(&[1]);
    for (time, expected) in [
        (0, 0),
        (39, 0),
        (40, 40),
        (12_345, 12_320),
        (99_999, 19_960),
    ] {
        reader.seek(time * MS).unwrap();
        let packet = reader.next_packet().unwrap().unwrap();
        assert_eq!(packet.time, Some(expected * MS));
    }
    // A track that is chosen later goes on where the others are.
    reader.seek(5000 * MS).unwrap();
    reader.next_packet().unwrap();
    reader.select(&[0, 1]);
    let packets = packets(&mut reader);
    assert_eq!(times(&packets, 0)[0], 5000);
}

#[test]
fn interrupted_recording() {
    let data = simple().write(AviIndex::Old);
    let mut whole = open(data.clone());
    let all = packets(&mut whole);
    // In the contents of a chunk with sound.
    let end = all[601].offset as usize + 100;
    let mut data = data[..end].to_vec();
    let movi = data.windows(4).position(|four| four == b"movi").unwrap();
    // The size was not written yet.
    data[movi - 4..movi].fill(0);
    let mut reader = open(data);
    let found = packets(&mut reader);
    assert_eq!(found[..601], all[..601]);
    assert_eq!(found.len(), 602);
    assert!(found[601].is_damaged);
    assert_eq!(found[601].data, all[601].data[..92]);
}

#[test]
fn damaged_chunks() {
    let data = simple().write(AviIndex::None);
    let all = packets(&mut open(data.clone()));
    // The header of a chunk, and the size of another one.
    let mut damaged = data;
    let [first, second] = [100, 201].map(|number: usize| all[number].offset as usize);
    damaged[first..first + 8].fill(0xee);
    damaged[second + 6] = 0x33;
    let found = packets(&mut open(damaged));
    assert_eq!(found.len(), all.len() - 1);
    let contents = |packet: &Packet| (packet.track, packet.data.clone());
    let mut expected: Vec<_> = all.iter().map(contents).collect();
    expected.remove(100);
    let mut found: Vec<_> = found.iter().map(contents).collect();
    // The chunk before the damage is read as usual.
    found.sort();
    expected.sort();
    assert!(found == expected);
}

/// If all sound comes after the video, reading goes back and forth.
#[test]
fn separate_tracks() {
    let mut avi = Avi::default();
    avi.video(b"MJPG", &[]);
    avi.pcm();
    (0..500).for_each(|_| avi.add(b"00dc", &[1; 10], true));
    // A single chunk with 20 seconds.
    avi.add(b"01wb", &vec![7; 320_000], true);
    let mut reader = open(avi.write(AviIndex::Old));
    let all = packets(&mut reader);
    let mut last = [0, 0];
    for packet in &all {
        last[packet.track] = packet.time.unwrap() / MS;
        assert!(
            last[0] - last[1] < 7000 && last[1] - last[0] < 7000,
            "{last:?}"
        );
    }
    let sound = all.iter().filter(|packet| packet.track == 1);
    assert_eq!(
        sound.map(|packet| packet.data.len()).sum::<usize>(),
        320_000
    );
    assert_eq!(reader.duration(), Some(20_000 * MS));
}

#[test]
fn divx_subtitles() {
    for fourcc in [b"DXSB", b"DXSA"] {
        let mut avi = Avi::default();
        avi.video(b"DX50", &[]);
        avi.video(fourcc, &[]);
        avi.header(b"strn", b"Calypso\0");
        for number in 0..1000 {
            let kind = if number % 50 == 0 { 'I' } else { 'P' };
            avi.add(b"00dc", &picture(kind, 1), number % 50 == 0);
            if number % 100 == 50 {
                // From 3 seconds on, every 4 seconds, for 1.5 seconds.
                let start = number * 40 + 1000;
                avi.add(b"01sb", &subtitle(start, start + 1500), true);
            }
        }
        for index in INDEXES {
            let mut reader = open(avi.write(index));
            let track = &reader.tracks()[1];
            assert_eq!(
                (track.kind(), track.codec()),
                (TrackKind::Subtitle, Codec::Xsub)
            );
            assert_eq!(track.fourcc(), Some(*fourcc));
            assert_eq!(track.name(), Some("Calypso"));
            let all = packets(&mut reader);
            let expected: Vec<i64> = (0..10).map(|n| 3000 + n * 4000).collect();
            assert_eq!(times(&all, 1), expected);
            let first = all.iter().find(|packet| packet.track == 1).unwrap();
            assert_eq!(first.duration, Some(1500 * MS));
            assert_eq!(first.data, subtitle(3000, 4500));
            assert!(first.is_key);
            // One that is still there, and one that has ended.
            for (time, next) in [(4000, 3000), (6000, 7000), (0, 3000), (39_990, 39_000)] {
                reader.seek(time * MS).unwrap();
                assert_eq!(
                    times(&packets(&mut reader), 1).first(),
                    Some(&next),
                    "{time}"
                );
            }
            // Without video.
            reader.select(&[1]);
            reader.seek(12_000 * MS).unwrap();
            assert_eq!(times(&packets(&mut reader), 1)[0], 11_000);
        }
    }
}

/// Subtitles at the end of the file come when they are needed.
#[test]
fn subtitles_after_everything() {
    let mut avi = Avi::default();
    avi.video(b"MJPG", &[]);
    avi.video(b"DXSB", &[]);
    (0..1000).for_each(|_| avi.add(b"00dc", &[1; 10], true));
    for start in (1000..39_000).step_by(2000) {
        avi.add(b"01sb", &subtitle(start, start + 1000), true);
    }
    let mut now = 0;
    for packet in packets(&mut open(avi.write(AviIndex::Old))) {
        let time = packet.time.unwrap();
        match packet.track {
            0 => now = time,
            _ => assert!(time >= now, "{time} at {now}"),
        }
    }
}

#[test]
fn subtitle_files() {
    let mut avi = Avi::default();
    avi.video(b"MJPG", &[]);
    avi.stream(b"txts", [1, 1], 0, &[]);
    (0..100).for_each(|_| avi.add(b"00dc", &[1; 10], true));
    let file = b"1\n00:00:01,000 --> 00:00:02,000\nWhiplash\n";
    let mut data = b"GAB2\0\x02\0\x0e\0\0\0F\0r\0e\0n\0c\0h\0\0\0\x04\0".to_vec();
    data.extend((file.len() as u32).to_le_bytes());
    data.extend(file);
    avi.add(b"01tx", &data, true);
    let mut reader = open(avi.write(AviIndex::Old));
    let track = &reader.tracks()[1];
    assert_eq!(track.codec(), Codec::SubtitleFile);
    assert_eq!(track.name(), Some("French"));
    for _ in 0..2 {
        let first = reader.next_packet().unwrap().unwrap();
        assert_eq!((first.track, first.time), (1, Some(0)));
        assert_eq!(first.data, file);
        reader.seek(3000 * MS).unwrap();
    }
}

fn mpeg4(chunks: &[&[(char, u8)]]) -> Vec<(u8, i64, Option<i64>)> {
    let mut avi = Avi::default();
    // A video object layer, with 25 units per second.
    let bits = "00000000100001000100000000000110011010000001000000100000001100001000";
    let bytes = bits.as_bytes().chunks(8);
    let bytes = bytes.map(|bits| bits.iter().fold(0, |byte, bit| byte << 1 | (bit - b'0')));
    let layer: Vec<u8> = [0, 0, 1, 0x20].into_iter().chain(bytes).collect();
    avi.video(b"XVID", &layer);
    for chunk in chunks {
        let pictures = chunk.iter().map(|&(kind, content)| match kind {
            // Nothing changes.
            'N' => vec![0, 0, 1, 0xb6, 0x50, 0x40],
            _ => picture(kind, content),
        });
        let is_key = chunk.first().is_some_and(|(kind, _)| *kind == 'I');
        avi.add(b"00dc", &pictures.collect::<Vec<_>>().concat(), is_key);
    }
    let packets = packets(&mut open(avi.write(AviIndex::Old)));
    let found = packets.iter().map(|packet| {
        let time = packet.time.unwrap() / MS / 40;
        let decode_time = packet.decode_time.map(|time| time / MS / 40);
        (packet.data[packet.data.len() - 1], time, decode_time)
    });
    found.collect()
}

#[test]
fn order_of_pictures() {
    let expected = [
        (0, 0, None),
        (1, 3, Some(0)),
        (2, 1, None),
        (3, 2, None),
        (4, 4, None),
    ];
    // As decoders need them.
    let plain = mpeg4(&[
        &[('I', 0)],
        &[('P', 1)],
        &[('B', 2)],
        &[('B', 3)],
        &[('P', 4)],
    ]);
    assert_eq!(plain, expected);
    // As DivX and Xvid store them, so that there is one to show for each chunk.
    let packed: &[&[_]] = &[
        &[('I', 0)],
        &[('P', 1), ('B', 2)],
        &[('B', 3)],
        &[('N', 0)],
        &[('P', 4)],
    ];
    assert_eq!(mpeg4(packed), expected);
    let mut empty = packed.to_vec();
    empty[3] = &[];
    assert_eq!(mpeg4(&empty), expected);
    // One that was left out lasts longer.
    let dropped = mpeg4(&[&[('I', 0)], &[], &[('P', 1)]]);
    assert_eq!(dropped, [(0, 0, None), (1, 2, None)]);
}

#[test]
fn h264_as_in_mp4() {
    let mut avi = Avi::default();
    let config = [
        1, 66, 0, 10, 0xff, 0xe1, 0, 4, 0x67, 66, 0, 10, 1, 0, 2, 0x68, 0xce,
    ];
    avi.video(b"avc1", &config);
    avi.add(b"00dc", &[0, 0, 0, 3, 0x65, 0x88, 1, 0, 0, 0, 1, 9], true);
    let mut reader = open(avi.write(AviIndex::Old));
    let config = reader.tracks()[0].config().unwrap();
    assert_eq!(
        config,
        [0, 0, 0, 1, 0x67, 66, 0, 10, 0, 0, 0, 1, 0x68, 0xce]
    );
    let packet = reader.next_packet().unwrap().unwrap();
    assert_eq!(packet.data, [0, 0, 0, 1, 0x65, 0x88, 1, 0, 0, 0, 1, 9]);
    assert!(packet.is_key);
}

/// MP3 with a constant bit rate does not care where chunks start.
#[test]
fn frames_across_chunks() {
    let mut avi = Avi::default();
    let format = [
        0x50, 0, 1, 0, 0x80, 0xbb, 0, 0, 0xa0, 0x0f, 0, 0, 1, 0, 0, 0,
    ];
    avi.stream(b"auds", [1, 4000], 1, &format);
    let sound: Vec<u8> = (0..100).flat_map(common::mp2).collect();
    sound
        .chunks(250)
        .for_each(|part| avi.add(b"00wb", part, true));
    let mut reader = open(avi.write(AviIndex::Old));
    let all = packets(&mut reader);
    assert_eq!(times(&all, 0), (0..100).map(|n| n * 24).collect::<Vec<_>>());
    for time in (0..2400).step_by(7) {
        reader.seek(time * MS).unwrap();
        let first = reader.next_packet().unwrap().unwrap();
        assert_eq!(first.time.unwrap() / MS, time / 24 * 24, "{time}");
    }
    assert_eq!(reader.duration(), Some(2400 * MS));
}

/// Flags in the index can be wrong, but the pictures tell.
#[test]
fn wrong_keys() {
    for flag in [true, false] {
        let mut avi = Avi::default();
        avi.video(b"DIVX", &[]);
        for number in 0..100 {
            let kind = if number % 20 == 0 { 'I' } else { 'P' };
            avi.add(b"00dc", &picture(kind, 1), flag);
        }
        let mut reader = open(avi.write(AviIndex::Old));
        reader.seek(2000 * MS).unwrap();
        let first = reader.next_packet().unwrap().unwrap();
        assert_eq!((first.time, first.is_key), (Some(1600 * MS), true));
    }
}

/// A file of FFmpeg, compared with what ffprobe says.
#[test]
fn clip() {
    let mut reader = open(std::fs::read("tests/data/clip.avi").unwrap());
    let [video, audio] = reader.tracks() else {
        panic!("wrong number of tracks");
    };
    assert_eq!(
        (video.codec(), audio.codec()),
        (Codec::Mpeg4Video, Codec::Mp3)
    );
    let info = video.video().unwrap();
    assert_eq!((info.width, info.height), (64, 48));
    assert_eq!(info.pixel_aspect, Some((1, 1)));
    let info = audio.audio().unwrap();
    assert_eq!((info.sample_rate, info.channels), (48000, 1));
    assert_eq!(audio.format_tag(), Some(0x55));

    let packets = packets(&mut reader);
    let list = std::fs::read_to_string("tests/data/clip.avi.packets").unwrap();
    assert_eq!(packets.len(), list.lines().count());
    for (track, unit) in [(0, 40 * MS), (1, 24 * MS)] {
        let start = format!("{track} ");
        let ours = packets.iter().filter(|packet| packet.track == track);
        let mut times = Vec::new();
        let mut expected = Vec::new();
        for (packet, line) in ours.zip(list.lines().filter(|line| line.starts_with(&start))) {
            let fields: Vec<&str> = line.split(' ').collect();
            times.push(packet.time.unwrap());
            expected.push(fields[2].parse::<i64>().unwrap() * unit);
            assert_eq!(packet.data.len().to_string(), fields[3], "{line}");
            assert_eq!(packet.is_key, fields[4].starts_with('K'), "{line}");
            assert_eq!(format!("{:08x}", common::crc32(&packet.data)), fields[5]);
        }
        // Every picture is shown at one of the times for decoding.
        times.sort();
        assert_eq!(times, expected);
    }
}

#[test]
fn no_streams() {
    let data = b"RIFF\x10\0\0\0AVI LIST\x04\0\0\0hdrl".to_vec();
    let error = Reader::open(std::io::Cursor::new(data)).unwrap_err();
    assert!(matches!(error, Error::Invalid(_)));
}
