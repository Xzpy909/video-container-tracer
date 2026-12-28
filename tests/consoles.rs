//! Reads PMF of the PSP and USM of CRI that are made by hand. The pictures come from
//! clips that FFmpeg made.

mod common;

use std::fs;

use common::{ProgramStream, Usm, open, packets, psmf};
use video_container_tracer::{Codec, Format, Packet, TrackKind};

fn of_track(packets: &[Packet], track: usize) -> Vec<Packet> {
    let packets = packets.iter().filter(|packet| packet.track == track);
    packets.cloned().collect()
}

/// The pictures of a clip.
fn pictures(name: &str) -> Vec<Packet> {
    let mut reader = open(fs::read(format!("tests/data/{name}")).unwrap());
    of_track(&packets(&mut reader), 0)
}

/// Pictures of H.264 that are shown in the order in which they are stored.
fn in_order(count: u8) -> Vec<Vec<u8>> {
    let first = &pictures("clip.ts")[0].data;
    let parameters = first
        .windows(4)
        .position(|part| part == [0, 0, 1, 0x65])
        .unwrap();
    (0..count)
        .map(|number| {
            let is_key = number % 15 == 0;
            let mut data = if is_key {
                first[..parameters].to_vec()
            } else {
                vec![0, 0, 0, 1, 9, 0xf0]
            };
            data.extend([
                0,
                0,
                1,
                if is_key { 0x65 } else { 0x41 },
                0x9a,
                number | 0x80,
            ]);
            data.extend([number | 0x80; 700]);
            data
        })
        .collect()
}

/// A frame of ATRAC3+ in stereo, with 44100 Hz.
fn atrac(content: u8) -> Vec<u8> {
    let mut frame = vec![content; 8 + 376];
    frame[..8].copy_from_slice(&[0x0f, 0xd0, 0x28, 0x2e, 0, 0, 0, 0]);
    frame
}

#[test]
fn psp() {
    let mut stream = ProgramStream::default();
    let mut sound = Vec::new();
    for number in 0..60 {
        sound.extend(atrac(number));
    }
    // Parts have the number of the track, and where the next frame starts.
    let mut parts = sound.chunks(500).enumerate();
    for (number, picture) in (0u64..).zip(in_order(80)) {
        let time = 90_000 + 3003 * number;
        stream.pack(time - 3003);
        // Only some have a time.
        stream.packet(0xe0, (number % 15 == 0).then_some(time), &picture);
        if let Some((index, part)) = parts.next() {
            let next = (index * 500).next_multiple_of(384) - index * 500;
            let mut data = vec![0, 0, 0, next as u8];
            data[2..].copy_from_slice(&(next as u16).to_be_bytes());
            data.extend(part);
            let frame = (index as u64 * 500).div_ceil(384);
            stream.packet(0xbd, Some(90_000 + frame * 2048 * 90_000 / 44100), &data);
        }
    }
    let mut reader = open(psmf(&stream));
    assert_eq!(reader.format(), Format::Psmf);
    let [video, sound] = reader.tracks() else {
        panic!("{:?}", reader.tracks());
    };
    assert_eq!((video.codec(), video.id()), (Codec::H264, 0xe0));
    assert_eq!((sound.codec(), sound.id()), (Codec::Atrac3Plus, 0xbd00));
    let audio = sound.audio().unwrap();
    assert_eq!((audio.channels, audio.sample_rate), (2, 44100));
    let all = packets(&mut reader);
    let video = of_track(&all, 0);
    assert_eq!(video.len(), 80);
    for (number, packet) in (0i64..).zip(&video) {
        let time = packet.time.or(packet.decode_time).unwrap() - video[0].time.unwrap();
        assert!((time - number * 1_001_000_000 / 30).abs() < 20_000);
        assert_eq!(packet.is_key, number % 15 == 0);
    }
    let sound = of_track(&all, 1);
    assert_eq!(sound.len(), 60);
    for (number, packet) in (0..).zip(&sound) {
        assert_eq!(packet.data, atrac(number));
        assert!(packet.duration.is_some_and(|time| time / 1000 == 46439));
    }
    for time in [0, 400_000_000, 1_300_000_000, 9_000_000_000] {
        reader.seek(time).unwrap();
        let rest = of_track(&packets(&mut reader), 0);
        let mut keys = video.iter().filter(|packet| packet.is_key);
        assert!(rest[0] == *keys.rfind(|key| key.time.unwrap() <= time).unwrap());
        assert!(video.ends_with(&rest));
    }
}

/// Blocks of ADX, whose first bits are always 0.
fn adx(content: u8, count: usize) -> Vec<u8> {
    [[&[1, content][..], &[content; 16]].concat()]
        .concat()
        .repeat(count)
}

/// USM with MPEG-1, ADX in stereo and subtitles.
fn usm(is_encrypted: bool) -> (Vec<u8>, Vec<Packet>) {
    let pictures = pictures("mpeg1.mpg");
    let count = pictures.len() as u32;
    let mut usm = Usm::new();
    // The sound can be first.
    usm.sound(0, 2, 48000, 1600 * count);
    usm.video(b"@SFV", 0, 1, [160, 90], count);
    usm.chunk(b"@SFA", 0, Usm::STREAM, [0, 30000], &Usm::adx(2, 0));
    let hide = |data: &mut [u8], from: usize| {
        let bytes = data.iter_mut().skip(from).enumerate();
        bytes.for_each(|(index, byte)| *byte ^= 0x91 | ((index % 32) as u8 * 2));
    };
    for (number, picture) in (0..).zip(&pictures) {
        let mut data = picture.data.clone();
        if is_encrypted && data.len() >= 0x240 {
            hide(&mut data, 0x40);
        }
        usm.picture(b"@SFV", 0, number, &data);
        let mut sound = adx(number as u8, 100);
        if number + 1 == count {
            sound.extend([0x80, 1, 0, 14]);
            sound.resize(sound.len() + 32, 0);
        }
        if is_encrypted {
            hide(&mut sound, 0x140);
        }
        usm.chunk(b"@SFA", 0, Usm::STREAM, [number * 1001, 30000], &sound);
        if number == 7 {
            usm.subtitle(0, 250, 1500, "Calypso has landed.");
            usm.subtitle(1, 250, 1500, "Calypso ist gelandet.");
        }
        if number == 20 {
            usm.subtitle(0, 700, 300, "Who is there?");
        }
    }
    (usm.data, pictures)
}

fn check_subtitles(all: &[Packet], first: usize) {
    let english = of_track(all, first);
    let texts: Vec<_> = english
        .iter()
        .map(|p| {
            (
                p.time.unwrap() / 1_000_000,
                p.duration.unwrap() / 1_000_000,
                &p.data[..],
            )
        })
        .collect();
    let expected: [(_, _, &[u8]); 2] = [
        (250, 1500, b"Calypso has landed."),
        (700, 300, b"Who is there?"),
    ];
    assert_eq!(texts, expected);
    assert_eq!(of_track(all, first + 1)[0].data, b"Calypso ist gelandet.");
}

#[test]
fn usm_with_mpeg_1() {
    let (data, pictures) = usm(false);
    let mut reader = open(data);
    assert_eq!(reader.format(), Format::Usm);
    let tracks: Vec<_> = reader
        .tracks()
        .iter()
        .map(|t| (t.id(), t.codec()))
        .collect();
    let expected = [
        (0, Codec::Mpeg1Video),
        (0x100, Codec::Adx),
        (0x300, Codec::Text),
        (0x301, Codec::Text),
    ];
    assert_eq!(tracks, expected);
    assert!(reader.tracks().iter().all(|track| !track.is_encrypted()));
    let sound = &reader.tracks()[1];
    assert_eq!(sound.config(), Some(&Usm::adx(2, 0)[..]));
    assert_eq!(sound.audio().unwrap().channels, 2);
    let count = pictures.len() as i64;
    assert_eq!(reader.duration(), Some((count * 1_001_000_000 + 15) / 30));
    let all = packets(&mut reader);
    let video = of_track(&all, 0);
    assert_eq!(video.len(), pictures.len());
    let mut times: Vec<_> = video.iter().map(|packet| packet.time.unwrap()).collect();
    for (found, expected) in video.iter().zip(&pictures) {
        assert!(found.data == expected.data);
        assert_eq!(found.is_key, expected.is_key);
    }
    // Some are shown after others that follow them.
    assert!(!times.is_sorted());
    times.sort();
    times.dedup();
    assert_eq!(times.len(), pictures.len());
    let sound = of_track(&all, 1);
    assert_eq!(sound.len(), pictures.len());
    for (number, packet) in (0..).zip(&sound) {
        assert_eq!(packet.data, adx(number as u8, 100));
        assert_eq!(packet.time, Some((number * 100_000_000 + 1) / 3));
    }
    check_subtitles(&all, 2);
    for time in (0..30).map(|time| time * 100_000_000) {
        reader.seek(time).unwrap();
        let rest = packets(&mut reader);
        let mut keys = video.iter().filter(|packet| packet.is_key);
        assert!(of_track(&rest, 0)[0] == *keys.rfind(|key| key.time.unwrap() <= time).unwrap());
        for track in 0..4 {
            assert!(of_track(&all, track).ends_with(&of_track(&rest, track)));
        }
    }
}

#[test]
fn protected_usm() {
    let (data, _) = usm(true);
    let mut reader = open(data);
    let protected: Vec<_> = reader.tracks().iter().map(|t| t.is_encrypted()).collect();
    assert_eq!(protected, [true, true, false, false]);
    let all = packets(&mut reader);
    assert!(all.iter().all(|packet| packet.track >= 2));
    check_subtitles(&all, 2);
    reader.seek(700_000_000).unwrap();
    assert_eq!(packets(&mut reader)[0].data, b"Who is there?");
}

#[test]
fn damaged_usm() {
    let (mut data, pictures) = usm(false);
    let all = packets(&mut open(data.clone()));
    let place = of_track(&all, 0)[10].offset as usize;
    // Without its size, the next chunk is hard to find.
    data[place + 4..place + 8].fill(0xff);
    data.splice(place + 100..place + 100, [1, 2, 3]);
    let found = packets(&mut open(data));
    assert_eq!(of_track(&found, 0).len(), pictures.len() - 1);
    assert_eq!(of_track(&found, 1).len(), of_track(&all, 1).len());
}

/// A frame of VP9 in the way of IVF.
fn ivf(number: u8, is_key: bool) -> Vec<u8> {
    let frame = [if is_key { 0x82 } else { 0x86 }, 0x49, number, 9, 9];
    let mut data = Vec::new();
    if number == 0 {
        data.extend(b"DKIF\0\0\x20\0VP90");
        data.resize(32, 0);
    }
    data.extend((frame.len() as u32).to_le_bytes());
    data.extend(u64::from(number).to_le_bytes());
    data.extend(frame);
    data
}

fn usm_with_vp9(encryption: u8) -> Vec<u8> {
    let mut usm = Usm::new();
    usm.video(b"@SFV", 0, 9, [1920, 1080], 60);
    usm.video(b"@ALP", 0, 9, [1920, 1080], 60);
    usm.sound(0, 4, 48000, 96000);
    let mut sound = Usm::hca(encryption);
    for number in 0..94 {
        let mut frame = [number; 64];
        frame[..2].fill(0xff);
        sound.extend(frame);
    }
    // The header is a chunk of its own, but frames can start anywhere.
    let (header, frames) = sound.split_at(0x36);
    usm.chunk(b"@SFA", 0, Usm::STREAM, [0, 30000], header);
    let mut frames = frames.chunks(100);
    for number in 0..60 {
        usm.picture(b"@SFV", 0, number, &ivf(number as u8, number % 20 == 0));
        usm.picture(b"@ALP", 0, number, &ivf(number as u8, number % 20 == 0));
        if let Some(frames) = frames.next() {
            usm.chunk(b"@SFA", 0, Usm::STREAM, [number * 1001, 30000], frames);
        }
    }
    usm.data
}

#[test]
fn usm_with_vp9_and_hca() {
    let mut reader = open(usm_with_vp9(0));
    let tracks: Vec<_> = reader
        .tracks()
        .iter()
        .map(|t| (t.id(), t.codec()))
        .collect();
    let expected = [(0, Codec::Vp9), (0x200, Codec::Vp9), (0x100, Codec::Hca)];
    assert_eq!(tracks, expected);
    assert_eq!(reader.tracks()[1].kind(), TrackKind::Video);
    assert_eq!(reader.tracks()[2].config(), Some(&Usm::hca(0)[..]));
    let all = packets(&mut reader);
    for track in 0..2 {
        let video = of_track(&all, track);
        assert_eq!(video.len(), 60);
        for (number, packet) in (0..).zip(video) {
            assert_eq!((packet.data.len(), packet.data[2]), (5, number as u8));
            assert_eq!(packet.is_key, number % 20 == 0);
            assert_eq!(packet.time, Some((number * 1_001_000_000 + 15) / 30));
        }
    }
    let sound = of_track(&all, 2);
    assert_eq!(sound.len(), 60 * 100 / 64);
    for (number, packet) in (0..).zip(&sound) {
        assert_eq!((packet.data.len(), packet.data[2]), (64, number as u8));
        assert_eq!(packet.time, Some((number * 64_000_000 + 1) / 3));
    }
    // 1 is not encrypted either, but 56 needs a key.
    assert!(!open(usm_with_vp9(1)).tracks()[0].is_encrypted());
    let mut reader = open(usm_with_vp9(56));
    assert!(reader.tracks().iter().all(|track| track.is_encrypted()));
    assert!(packets(&mut reader).is_empty());
}

#[test]
fn usm_with_h264() {
    let pictures = in_order(40);
    for flag in [0, 8] {
        let mut usm = Usm::new();
        usm.video(b"@SFV", 0, 5, [160, 90], 40);
        usm.sound(0, 2, 48000, 64000);
        usm.chunk(b"@SFA", 0, Usm::STREAM, [0, 30000], &Usm::adx(1, flag));
        for (number, picture) in (0..).zip(&pictures) {
            usm.picture(b"@SFV", 0, number, picture);
        }
        let mut reader = open(usm.data);
        assert_eq!(reader.tracks()[0].codec(), Codec::H264);
        // The header of the sound tells that everything is encrypted.
        assert_eq!(reader.tracks()[0].is_encrypted(), flag == 8);
        let all = packets(&mut reader);
        assert_eq!(all.len(), if flag == 8 { 0 } else { 40 });
        assert!(
            all.iter()
                .zip(&pictures)
                .all(|(found, data)| found.data == *data)
        );
    }
}
