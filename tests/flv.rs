//! FLV files of FFmpeg, and files made by hand for what it does not write.

mod common;

use std::fs;

use common::{Flv, crc32, open, packets, with_sizes};
use video_container_tracer::{Codec, Error, Format, Packet, Reader, TrackKind};

const MS: i64 = 1_000_000;

const SOUND: u8 = 8;
const VIDEO: u8 = 9;
const SCRIPT: u8 = 18;

/// The configuration of H.264 with a size of 2 bytes, and a parameter set that has
/// only its number.
fn avc(number: u8) -> Vec<u8> {
    vec![
        0x17, 0, 0, 0, 0, 1, 66, 0, 10, 0xfd, 0xe1, 0, 2, 0x67, number, 0,
    ]
}

fn times(packets: &[Packet], track: usize) -> Vec<i64> {
    let packets = packets.iter().filter(|packet| packet.track == track);
    packets.map(|packet| packet.time.unwrap() / MS).collect()
}

/// Screen Video with a key every second, and sound with 8000 samples per second.
fn simple(start: i32, seconds: i32) -> Flv {
    let mut flv = Flv::default();
    for number in 0..seconds * 25 {
        let time = start + number * 40;
        let first = if number % 25 == 0 { 0x13 } else { 0x23 };
        let mut picture = vec![first, 0x30, 64, 0x20, 48];
        picture.resize(200, number as u8);
        flv.tag(VIDEO, time, &picture);
        flv.tag(SOUND, time, &[&[0x72][..], &[number as u8; 320]].concat());
    }
    flv
}

#[test]
fn clips() {
    // The first time in the file is not 0 with B-frames.
    for (name, codecs, start) in [
        ("clip.flv", [Codec::H264, Codec::Aac], 59),
        ("flash.flv", [Codec::Mp3, Codec::SorensonH263], 0),
    ] {
        let data = fs::read(format!("tests/data/{name}")).unwrap();
        assert_eq!(Format::detect(&data[..2048]), Some(Format::Flv));
        let mut reader = open(data);
        assert_eq!(reader.format(), Format::Flv);
        let duration = reader.duration().unwrap() / MS;
        assert!((2000..2100).contains(&duration), "{duration}");
        let ours: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
        assert_eq!(ours, codecs);
        for track in reader.tracks() {
            if track.kind() == TrackKind::Video {
                let info = track.video().unwrap();
                assert_eq!((info.width, info.height), (64, 48));
            } else {
                let rate = if name == "clip.flv" { 48000 } else { 22050 };
                let info = track.audio().unwrap();
                assert_eq!((info.sample_rate, info.channels), (rate, 1));
            }
        }
        if name == "clip.flv" {
            let config = reader.tracks()[0].config().unwrap();
            assert!(config.starts_with(&[0, 0, 0, 1, 0x67]));
        }

        let packets = packets(&mut reader);
        let list = fs::read_to_string(format!("tests/data/{name}.packets")).unwrap();
        assert_eq!(packets.len(), list.lines().count());
        for (track, codec) in codecs.into_iter().enumerate() {
            let first = format!("{track} ");
            let lines = list.lines().filter(|line| line.starts_with(&first));
            let ours = packets.iter().filter(|packet| packet.track == track);
            for (packet, line) in ours.zip(lines) {
                let fields: Vec<&str> = line.split(' ').collect();
                let time = |time: i64| (time / MS + start).to_string();
                assert_eq!(time(packet.time.unwrap()), fields[1], "{line}");
                let decoding = packet.decode_time.or(packet.time);
                assert_eq!(time(decoding.unwrap()), fields[2], "{line}");
                assert_eq!(packet.is_key, fields[4].starts_with('K'), "{line}");
                assert!(!packet.is_damaged);
                let data = match codec {
                    Codec::H264 => with_sizes(&packet.data),
                    _ => packet.data.clone(),
                };
                assert_eq!(data.len().to_string(), fields[3], "{line}");
                assert_eq!(format!("{:08x}", crc32(&data)), fields[5], "{line}");
            }
        }
    }
}

/// Recordings of streams start at any time, which counts as 0.
#[test]
fn seeking() {
    for start in [0, 5_000_000, -3000] {
        let mut reader = open(simple(start, 100).data);
        assert!(reader.duration() == Some(100_000 * MS));
        let all = packets(&mut reader);
        let expected: Vec<_> = (0..2500).map(|number| number * 40).collect();
        assert_eq!(times(&all, 0), expected);
        assert_eq!(times(&all, 1), expected);
        for time in (-1500..103_000).step_by(777).chain([40_000, 39_999]) {
            reader.select(&[0, 1]);
            reader.seek(time * MS).unwrap();
            let rest = packets(&mut reader);
            let key = time.clamp(0, 99_999) / 1000 * 1000;
            assert_eq!(times(&rest, 0)[0], key, "{time}");
            assert_eq!(times(&rest, 1)[0], key, "{time}");
            assert!(all.ends_with(&rest));
            reader.select(&[1]);
            reader.seek(time * MS).unwrap();
            let packet = reader.next_packet().unwrap().unwrap();
            assert_eq!(packet.time.unwrap() / MS, time.clamp(0, 99_999) / 40 * 40);
        }
    }
}

/// The sound for a key picture can come before it in the file, and the only key can
/// be far away.
#[test]
fn seeking_far_back() {
    let mut flv = Flv::default();
    flv.tag(SOUND, 0, &[0x72; 321]);
    for time in (0..60_000).step_by(40) {
        flv.tag(SOUND, time + 200, &[0x72; 321]);
        let first = if time == 1000 { 0x12 } else { 0x22 };
        flv.tag(VIDEO, time, &[&[first][..], &[7; 3000]].concat());
    }
    let mut reader = open(flv.data);
    let all = packets(&mut reader);
    for time in [1000, 30_000, 59_000] {
        reader.seek(time * MS).unwrap();
        let rest = packets(&mut reader);
        let first = |track: &usize| times(&rest, *track)[0];
        let video = rest
            .iter()
            .find(|packet| packet.data.len() == 3000)
            .unwrap()
            .track;
        assert_eq!((first(&video), first(&(1 - video))), (1000, 1000));
        assert!(rest.len() < all.len());
    }
}

#[test]
fn damaged_parts() {
    let data = simple(0, 10).data;
    let all = packets(&mut open(data.clone()));
    let at = |number: usize| all[number].offset as usize;

    // In the middle of a picture, bytes are missing.
    let mut damaged = data.clone();
    damaged.drain(at(100) + 50..at(100) + 60);
    let found = packets(&mut open(damaged));
    assert_eq!(found.len(), all.len());
    let is_damaged = |packet: &&Packet| packet.is_damaged;
    assert_eq!(found.iter().filter(is_damaged).count(), 1);
    assert!(found[100].is_damaged);
    assert_eq!(found[100].data.len(), all[100].data.len() - 10);

    // The type and the size of others are wrong.
    let mut damaged = data.clone();
    damaged[at(200)] = 0x77;
    damaged[at(301) + 1] = 0x20;
    let found = packets(&mut open(damaged));
    assert_eq!(found.len(), all.len() - 1);
    assert!(found[..200] == all[..200]);
    assert!(found[300].is_damaged && found[300].data == all[301].data);
    assert!(found[301..] == all[302..]);

    // The file ends in the middle.
    let found = packets(&mut open(data[..at(400) + 100].to_vec()));
    assert_eq!(found.len(), 401);
    assert!(found[..400] == all[..400]);
    assert!(found[400].is_damaged);

    // The sizes at the end of all tags are wrong.
    let mut damaged = data.clone();
    for packet in &all[1..] {
        damaged[packet.offset as usize - 4..packet.offset as usize].fill(0);
    }
    let mut reader = open(damaged);
    assert!(packets(&mut reader) == all);
    reader.seek(5000 * MS).unwrap();
    assert_eq!(reader.next_packet().unwrap().unwrap().time, Some(5000 * MS));

    // Another file follows, whose times start again.
    let joined = [&data[..], &data].concat();
    let found = packets(&mut open(joined));
    assert_eq!(found.len(), 2 * all.len());
    assert!(found.iter().all(|packet| !packet.is_damaged));
}

#[test]
fn changed_parameter_sets() {
    let mut flv = Flv::default();
    let picture = [0x17, 1, 0, 0, 0, 0, 2, 0x65, 9];
    for (time, number) in [(0, 1), (40, 1), (80, 2), (120, 2), (160, 1)] {
        flv.tag(VIDEO, time, &avc(number));
        flv.tag(VIDEO, time, &picture);
    }
    // The end of the stream, and a command for the player.
    flv.tag(VIDEO, 200, &[0x17, 2, 0, 0, 0]);
    flv.tag(VIDEO, 200, &[0x57, 0]);
    let mut reader = open(flv.data);
    assert_eq!(reader.tracks().len(), 1);
    assert_eq!(reader.tracks()[0].config().unwrap(), [0, 0, 0, 1, 0x67, 1]);
    let plain = vec![0, 0, 0, 1, 0x65, 9];
    let with = |number| [&[0, 0, 0, 1, 0x67, number][..], &plain].concat();
    let expected = [
        plain.clone(),
        plain.clone(),
        with(2),
        plain.clone(),
        with(1),
    ];
    let data = |packets: Vec<Packet>| packets.into_iter().map(|p| p.data).collect::<Vec<_>>();
    assert_eq!(data(packets(&mut reader)), expected);
    // The decoder starts with the first ones again.
    reader.seek(120 * MS).unwrap();
    assert_eq!(data(packets(&mut reader)), [with(2), with(1)]);
}

#[test]
fn enhanced_rtmp() {
    let mut flv = Flv::default();
    let opus = b"OpusHead\x01\x02\0\0\x80\xbb\0\0\0\0\0";
    let flac = b"fLaC\x80\0\0\x22\x10\0\x10\0\0\0\0\0\0\0\x0b\xb8\x02\xf0";
    let header = |start: &[u8], fourcc: &[u8], rest: &[u8]| [start, fourcc, rest].concat();
    flv.tag(VIDEO, 0, &header(&[0x90], b"av01", &[0x81, 0, 12, 0]));
    flv.tag(SOUND, 0, &header(&[0x90], b"Opus", opus));
    // Another track of sound.
    flv.tag(
        SOUND,
        0,
        &header(&[0x95, 0], b"fLaC", &[&[1][..], flac].concat()),
    );
    for number in 0..10 {
        let time = number * 20;
        // 250 µs later than the time of the tag.
        let start = [if number == 0 { 0x97 } else { 0xa7 }, 2, 3, 0xd0, 0x90, 1];
        flv.tag(VIDEO, time, &header(&start, b"av01", &[0x12, 0, 1]));
        flv.tag(SOUND, time, &header(&[0x91], b"Opus", &[0x98, 1, 2]));
        let frame = [1, 0xff, 0xf8, 0xc9, 0, 0, 0];
        flv.tag(SOUND, time, &header(&[0x95, 1], b"fLaC", &frame));
    }
    let mut reader = open(flv.data);
    let tracks = reader.tracks();
    let found: Vec<_> = tracks.iter().map(|t| (t.codec(), t.id())).collect();
    assert_eq!(
        found,
        [(Codec::Av1, 9), (Codec::Opus, 8), (Codec::Flac, 0x801)]
    );
    assert_eq!(tracks[0].fourcc(), Some(*b"av01"));
    assert_eq!(tracks[0].config().unwrap(), [0x81, 0, 12, 0]);
    assert_eq!(tracks[1].config().unwrap(), opus);
    let sound = |track: usize| {
        let info = tracks[track].audio().unwrap();
        (info.sample_rate, info.channels)
    };
    assert_eq!((sound(1), sound(2)), ((48000, 2), (48000, 2)));
    let packets = packets(&mut reader);
    assert_eq!(packets.len(), 30);
    let first = |track| packets.iter().find(|p: &&Packet| p.track == track).unwrap();
    assert_eq!(first(0).time, Some(250_000));
    assert_eq!(first(0).data, [0x12, 0, 1]);
    assert_eq!(first(1).duration, Some(20 * MS));
    assert_eq!(first(2).duration, Some(4096 * 1_000_000_000 / 48000));
    let keys = packets.iter().filter(|p| p.track == 0 && p.is_key);
    assert_eq!(keys.count(), 1);
}

#[test]
fn vp6_and_text() {
    let mut flv = Flv::default();
    let mut metadata = b"\x02\0\x0aonMetaData\x08\0\0\0\x02".to_vec();
    metadata.extend(b"\0\x05width\0\x40\x50\0\0\0\0\0\0");
    metadata.extend(b"\0\x06height\0\x40\x48\0\0\0\0\0\0\0\0\x09");
    flv.tag(SCRIPT, 0, &metadata);
    flv.tag(VIDEO, 0, &[0x14, 0x21, 0x10, 0x46, 3, 4, 3, 4]);
    flv.tag(VIDEO, 40, &[0x24, 0x21, 0x90, 1]);
    // One that this does not know, which has only the size in the metadata.
    flv.tag(VIDEO, 80, &[0x18, 1, 2]);
    let text = |text: &[u8]| {
        let start = b"\x02\0\x0aonTextData\x03\0\x08language\x02\0\x03por\0\x04text\x02";
        let size = (text.len() as u16).to_be_bytes();
        [start, &size[..], text, b"\0\0\x09"].concat()
    };
    flv.tag(SCRIPT, 60, &text("Olá, Calypso".as_bytes()));
    flv.tag(SCRIPT, 90, &text(b""));
    let mut reader = open(flv.data);
    let [vp6, other, text] = reader.tracks() else {
        panic!("wrong number of tracks");
    };
    assert_eq!((vp6.codec(), vp6.config()), (Codec::Vp6, Some(&[0x21][..])));
    let size = vp6.video().unwrap();
    assert_eq!((size.width, size.height), (62, 47));
    assert_eq!(
        (other.codec(), other.kind()),
        (Codec::Other, TrackKind::Video)
    );
    assert_eq!(other.stream_type(), 8);
    let size = other.video().unwrap();
    assert_eq!((size.width, size.height), (64, 48));
    assert_eq!(
        (text.codec(), text.kind()),
        (Codec::Text, TrackKind::Subtitle)
    );
    assert_eq!(text.language(), Some("por"));
    let packets = packets(&mut reader);
    let data: Vec<_> = packets.iter().map(|packet| &packet.data[..]).collect();
    let picture: &[u8] = &[0x10, 0x46, 3, 4, 3, 4];
    assert_eq!(
        data,
        [picture, &[0x90, 1], &[1, 2], "Olá, Calypso".as_bytes()]
    );
    assert_eq!(packets[3].time, Some(60 * MS));
}

/// The sound changes, for example because a server added a commercial.
#[test]
fn another_configuration_of_aac() {
    let mut flv = Flv::default();
    for (time, config) in [
        (0, [0x11, 0x90]),
        (1000, [0x12, 0x08]),
        (2000, [0x11, 0x90]),
    ] {
        flv.tag(SOUND, time, &[&[0xaf, 0][..], &config].concat());
        for number in 0..10 {
            flv.tag(SOUND, time + number * 21, &[0xaf, 1, number as u8]);
        }
    }
    // An encrypted track is only listed.
    flv.tag(VIDEO | 0x20, 0, &[0x12, 1, 2, 3]);
    let mut reader = open(flv.data);
    let tracks: Vec<_> = reader.tracks().iter().collect();
    let rates = tracks.iter().filter_map(|track| track.audio());
    let rates: Vec<_> = rates
        .map(|info| (info.sample_rate, info.channels))
        .collect();
    assert_eq!(rates, [(48000, 2), (44100, 1)]);
    assert!(tracks[2].is_encrypted());
    let numbers: Vec<_> = packets(&mut reader).iter().map(|p| p.track).collect();
    assert_eq!(numbers, [[0; 10], [1; 10], [0; 10]].concat());
}

#[test]
fn no_tracks() {
    let error = Reader::open(std::io::Cursor::new(Flv::default().data)).unwrap_err();
    assert!(matches!(error, Error::Invalid(_)));
}
