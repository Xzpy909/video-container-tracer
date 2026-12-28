//! Reads NSV and VIVO that are made by hand. The contents only have the first bytes
//! right.

mod common;

use common::{Nsv, Vivo, mp2, open, packets};
use video_container_tracer::{Codec, Format, Packet, TrackKind};

fn of_track(packets: &[Packet], track: usize) -> Vec<Packet> {
    let packets = packets.iter().filter(|packet| packet.track == track);
    packets.cloned().collect()
}

/// Seeks to many times, and compares with all packets.
fn check_seeking(data: &[u8], end: i64) {
    let mut reader = open(data.to_vec());
    let all = packets(&mut reader);
    let count = reader.tracks().len();
    for time in (-1..end / 37_000_000 + 2).map(|time| time * 37_000_000) {
        reader.seek(time).unwrap();
        let rest = packets(&mut reader);
        let mut keys = all.iter().filter(|p| p.track == 0 && p.is_key);
        let first = keys.clone().next().unwrap();
        let best = keys.rfind(|key| key.time.unwrap() <= time);
        assert!(of_track(&rest, 0)[0] == *best.unwrap_or(first), "{time}");
        for track in 0..count {
            assert!(of_track(&all, track).ends_with(&of_track(&rest, track)));
        }
    }
}

/// VP6 with a key picture in every tenth, and MP2 of 24 ms.
fn vp6(count: usize) -> Nsv {
    // 25 pictures in a second.
    let mut nsv = Nsv::new(b"VP61", b"MP3 ", 0xc2, 10);
    for number in 0..count {
        let is_key = number % 10 == 0;
        let mut picture = vec![number as u8; 700 + number];
        picture[0] = if is_key { 0x36 } else { 0xb6 };
        // Nothing changes in some of them.
        let picture = if number % 7 == 4 { &[] } else { &picture[..] };
        let sound: Vec<_> = (number * 5 / 3..(number + 1) * 5 / 3).collect();
        let sound: Vec<_> = sound.iter().flat_map(|&n| mp2(n as u8)).collect();
        nsv.chunk(is_key, &[], picture, &sound);
    }
    nsv
}

#[test]
fn nsv() {
    let nsv = vp6(100);
    let mut reader = open(nsv.data.clone());
    assert_eq!(reader.format(), Format::Nsv);
    let [video, sound] = reader.tracks() else {
        panic!("{:?}", reader.tracks());
    };
    assert_eq!(video.codec(), Codec::Vp6);
    assert_eq!(video.fourcc(), Some(*b"VP61"));
    let info = video.video().unwrap();
    assert_eq!((info.width, info.height), (320, 240));
    assert_eq!(sound.codec(), Codec::Mp3);
    assert_eq!(sound.audio().unwrap().sample_rate, 48000);
    let all = packets(&mut reader);
    let video = of_track(&all, 0);
    assert_eq!(video.len(), 100 - 14);
    let rate = 25;
    for packet in &video {
        let number = i64::from(packet.data[1]);
        assert_eq!(packet.time, Some(number * 1_000_000_000 / rate));
        assert_eq!(packet.is_key, number % 10 == 0);
        assert_eq!(packet.data.len(), 700 + number as usize);
    }
    let sound = of_track(&all, 1);
    assert_eq!(sound.len(), 166);
    assert_eq!(sound[0].time, Some(10_000_000));
    assert!(sound.iter().all(|packet| packet.data.len() == 96));
    check_seeking(&nsv.data, 4_000_000_000);
}

#[test]
fn nsv_in_the_middle_of_a_stream() {
    let nsv = vp6(60);
    let all = packets(&mut open(nsv.data.clone()));
    // It starts with the rest of a chunk, and with chunks before one with details.
    let cut = nsv.data[1000..].to_vec();
    let mut reader = open(cut);
    assert_eq!(reader.format(), Format::Nsv);
    let found = packets(&mut reader);
    let expected: Vec<_> = of_track(&all, 0)
        .into_iter()
        .filter(|p| p.data[1] >= 10)
        .collect();
    let found = of_track(&found, 0);
    assert_eq!(found.len(), expected.len());
    assert_eq!(found[0].time, Some(0));
    assert_eq!(found[0].data, expected[0].data);
}

#[test]
fn damaged_nsv() {
    let nsv = vp6(60);
    let all = packets(&mut open(nsv.data.clone()));
    // Some bytes too many between two chunks.
    let at = all
        .iter()
        .find(|p| p.track == 0 && p.data[1] == 26)
        .unwrap();
    let mut data = nsv.data.clone();
    let place = at.offset as usize;
    data.splice(place..place, [1, 2, 3, 4, 5, 6, 7]);
    let found = packets(&mut open(data));
    let contents = |packets: &[Packet]| -> Vec<_> {
        packets.iter().map(|p| (p.track, p.data.clone())).collect()
    };
    assert!(contents(&found) == contents(&all));
    // The end is missing.
    let mut data = nsv.data;
    data.truncate(data.len() - 300);
    let found = packets(&mut open(data));
    assert!(found.last().unwrap().is_damaged);
}

#[test]
fn nsv_with_subtitles_and_pcm() {
    let mut nsv = Nsv::new(b"RGB3", b"PCM ", 10, 0);
    let mut sound = vec![16, 1, 0x40, 0x1f];
    sound.extend([7; 1600]);
    for number in 0..20 {
        let extras = match number {
            5 => vec![
                b"\x02\0ASYN\x01\x02".to_vec(),
                Nsv::subtitles(&[
                    ("ENG", "Where is the Moonforge?", 2, 15),
                    ("Deutsch", "Wo ist die Mondschmiede?", 2, 15),
                ]),
            ],
            // This ends the one before.
            9 => vec![Nsv::subtitles(&[("ENG", "", 0, 0)])],
            _ => Vec::new(),
        };
        nsv.chunk(number % 5 == 0, &extras, &[number; 300], &sound);
    }
    let header = Nsv::header(28 + nsv.data.len() as u32, 2100);
    let data = [header, nsv.data].concat();
    let mut reader = open(data);
    assert_eq!(reader.duration(), Some(2_100_000_000));
    let all = packets(&mut reader);
    let [video, sound, english, german] = reader.tracks() else {
        panic!("{:?}", reader.tracks());
    };
    assert_eq!(video.codec(), Codec::Uncompressed);
    let audio = sound.audio().unwrap();
    assert_eq!((audio.channels, audio.sample_rate), (1, 8000));
    assert_eq!(audio.pcm.as_ref().unwrap().bits, 16);
    assert_eq!(english.kind(), TrackKind::Subtitle);
    assert_eq!(english.language(), Some("eng"));
    assert_eq!(german.name(), Some("Deutsch"));
    let sound = of_track(&all, 1);
    assert_eq!(sound[3].time, Some(300_000_000));
    assert_eq!(sound[3].duration, Some(100_000_000));
    assert_eq!(sound[3].data, [7; 1600]);
    let [subtitle] = &of_track(&all, 2)[..] else {
        panic!();
    };
    assert_eq!(subtitle.data, b"Where is the Moonforge?");
    assert_eq!(subtitle.time, Some(700_000_000));
    assert_eq!(subtitle.duration, Some(1_500_000_000));
    assert_eq!(of_track(&all, 3).len(), 1);
}

/// VIVO 2 has times in pictures that go up to 255, and VIVO 1 only up to 31.
fn vivo(is_version_2: bool) -> Vec<u8> {
    let mut vivo = Vivo::default();
    let version = if is_version_2 {
        "Version:Vivo/2.00"
    } else {
        "Version:Vivo/1.00"
    };
    vivo.text(&[version, "FPS:10.00", "Duration:000006000", "Title:Whiplash"]);
    let mut details = vec!["RecordType:2"];
    if is_version_2 {
        details.push("TimestampType:relative");
    }
    details.extend([
        "TimeUnitNumerator:000001000",
        "TimeUnitDenominator:000000030",
    ]);
    vivo.text(&details);
    for number in 0..60u8 {
        let time = u32::from(number) * 5;
        let (time, step) = match is_version_2 {
            true => (time as u8, if number == 0 { 0 } else { 5 }),
            false => (time as u8 & 31, time as u8),
        };
        // The size of some is a multiple of 128.
        let size = [100, 128, 300, 512][usize::from(number % 4)];
        let picture = Vivo::picture(time, number % 20 == 0, number | 0x80, size);
        let frame = [number; 40];
        match is_version_2 {
            true => vivo.video(step, &picture, &[&frame[..]; 5]),
            false => vivo.video(step, &picture, &[&frame[..24]; 3]),
        }
    }
    vivo.data
}

#[test]
fn both_versions_of_vivo() {
    for is_version_2 in [false, true] {
        let data = vivo(is_version_2);
        let mut reader = open(data.clone());
        assert_eq!(reader.format(), Format::Vivo);
        assert_eq!(reader.duration(), Some(6_000_000_000));
        let [video, sound] = reader.tracks() else {
            panic!("{:?}", reader.tracks());
        };
        let (codecs, rate, step) = match is_version_2 {
            true => ((Codec::VivoVideo, Codec::Siren), 16000, 20_000_000),
            false => ((Codec::H263, Codec::G7231), 8000, 30_000_000),
        };
        assert_eq!((video.codec(), sound.codec()), codecs);
        assert_eq!(sound.audio().unwrap().sample_rate, rate);
        let info = video.video().unwrap();
        assert_eq!((info.width, info.height), (176, 144));
        // Its first bits are those of the size and of the kind of picture.
        let all = packets(&mut reader);
        let video = of_track(&all, 0);
        assert_eq!(video.len(), 60);
        for (number, packet) in (0..).zip(&video) {
            assert_eq!(packet.time, Some((number * 500_000_000 + 1) / 3));
            assert_eq!(packet.is_key, number % 20 == 0);
            assert_eq!(packet.data.len(), [100, 128, 300, 512][number as usize % 4]);
            assert!(!packet.is_damaged);
        }
        for (number, packet) in (0..).zip(of_track(&all, 1)) {
            assert_eq!(packet.time, Some(number * step));
            assert_eq!(packet.duration, Some(step));
        }
        check_seeking(&data, 10_000_000_000);
    }
}

#[test]
fn vivo_without_an_end() {
    let mut data = vivo(true);
    let text = data
        .windows(9)
        .position(|part| part == b"Duration:")
        .unwrap();
    data.splice(text..text, *b"Length:999999\r\n");
    data[2] += 15;
    data.truncate(data.len() - 5);
    let mut reader = open(data);
    // It is not that of the header.
    assert!(reader.duration().unwrap() > 9_000_000_000);
    let all = packets(&mut reader);
    assert!(all.last().unwrap().is_damaged);
}
