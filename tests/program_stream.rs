//! Reads program streams made by hand, for what FFmpeg does not write.

mod common;

use std::fs;

use common::{ProgramStream, mp2, open, packets, pes};
use video_container_tracer::{Codec, Error, Format, Packet, Reader, TrackKind};

const SOUND: u8 = 0xc0;
const VIDEO: u8 = 0xe0;
const PRIVATE: u8 = 0xbd;

/// A picture of MPEG-2 with a number that makes it different from others. Key
/// pictures have a sequence header for 25 frames a second.
fn picture(kind: char, number: u8) -> Vec<u8> {
    let mut data = Vec::new();
    if kind == 'I' {
        data.extend([0, 0, 1, 0xb3, 0x04, 0, 0x30, 0x13, 0xff, 0xff, 0xe0, 0]);
        data.extend([0, 0, 1, 0xb5, 0x14, 0x82, 0, 1, 0, 0]);
    }
    let kind = "IPB".find(kind).unwrap() as u8 + 1;
    data.extend([0, 0, 1, 0, 0, kind << 3, 0]);
    data.extend([0, 0, 1, 0xb5, 0x8f, 0xff, 0xf3, 0x41, 0x80]);
    data.extend([0, 0, 1, 1, 0x22, number | 0x80, 0x33]);
    data
}

/// Two groups of pictures, of which only the first pictures have a time. The
/// time is in frames.
fn add_video(stream: &mut ProgramStream, start: u64) {
    for group in 0..2 {
        stream.pack((start + 6 * group) * 3600);
        for (index, kind) in "IBBPBB".chars().enumerate() {
            let time = (start + 6 * group + 2) * 3600 + 9000;
            let time = (index == 0).then_some(time);
            stream.packet(VIDEO, time, &picture(kind, index as u8));
        }
    }
}

fn frames(packets: &[Packet]) -> Vec<i64> {
    let times = packets.iter().map(|packet| packet.time.unwrap());
    times.map(|time| (time + 100) / 40_000_000).collect()
}

const ORDER: [i64; 12] = [2, 0, 1, 5, 3, 4, 8, 6, 7, 11, 9, 10];

#[test]
fn times_between_those_in_the_file() {
    let mut stream = ProgramStream::default();
    add_video(&mut stream, 0);
    let mut reader = open(stream.data);
    assert_eq!(reader.tracks()[0].codec(), Codec::Mpeg2Video);
    assert_eq!(reader.duration(), Some(480_000_000));
    let packets = packets(&mut reader);
    assert_eq!(frames(&packets), ORDER);
    // Those that others refer to are decoded earlier.
    let decoding = packets.iter().map(|packet| packet.decode_time);
    let decoding: Vec<_> = decoding
        .map(|time| time.map(|time| time / 40_000_000))
        .collect();
    assert_eq!(decoding[3], Some(2));
    assert_eq!(decoding[4], None);
}

/// Every recording starts with its own times, as in files of DVD recorders.
#[test]
fn joined_recordings() {
    let mut stream = ProgramStream::default();
    for start in [1000, 0, 500_000, 0] {
        add_video(&mut stream, start);
    }
    let mut reader = open(stream.data);
    assert_eq!(reader.duration(), Some(4 * 480_000_000));
    let all = packets(&mut reader);
    let expected = (0..4).flat_map(|part| ORDER.map(|time| time + 12 * part));
    assert_eq!(frames(&all), expected.collect::<Vec<_>>());
    for frame in 0..50 {
        reader.seek(frame * 40_000_000 + 1000).unwrap();
        let first = reader.next_packet().unwrap().unwrap();
        let mut keys = all.iter().filter(|packet| packet.is_key);
        let start = keys.clone().next().unwrap();
        let best = keys.rfind(|key| key.time.unwrap() <= frame * 40_000_000 + 1000);
        assert_eq!(&first, best.unwrap_or(start), "{frame}");
    }
}

/// A single wrong clock is not a new recording.
#[test]
fn wrong_clock() {
    let mut stream = ProgramStream::default();
    add_video(&mut stream, 100);
    stream.pack(0);
    add_video(&mut stream, 112);
    let mut reader = open(stream.data);
    let expected = (0..2).flat_map(|part| ORDER.map(|time| time + 12 * part));
    assert_eq!(frames(&packets(&mut reader)), expected.collect::<Vec<_>>());
}

/// Sound in the form of MPEG-1, with a filler of a different size each time.
#[test]
fn mpeg_1() {
    let mut stream = ProgramStream::mpeg_1();
    for number in 0..20 {
        let time = 90_000 + u64::from(number) * 2160;
        stream.pack(time - 9000);
        stream.packet(SOUND, Some(time), &mp2(number));
        // As at the end of the sectors of a Video CD.
        stream.data.extend(vec![0; usize::from(number)]);
    }
    let mut reader = open(stream.data);
    assert_eq!(reader.tracks()[0].codec(), Codec::Mp3);
    let packets = packets(&mut reader);
    assert_eq!(packets.len(), 20);
    for (number, packet) in (0..).zip(packets) {
        assert_eq!(packet.data, mp2(number));
        assert_eq!(packet.time, Some(i64::from(number) * 24_000_000));
        assert!(!packet.is_damaged);
    }
}

#[test]
fn subtitles() {
    let mut stream = ProgramStream::default();
    add_video(&mut stream, 0);
    let time = Some(9000 + 90_000);
    // Of a DVD, in two parts, with another track in between.
    stream.packet(PRIVATE, time, &[0x21, 0, 7, 0, 4, 1]);
    stream.packet(PRIVATE, time, &[0x20, 0, 4, 9, 9]);
    stream.packet(PRIVATE, None, &[0x21, 2, 3, 0xff]);
    // Of a Super Video CD, as the first track.
    stream.packet(PRIVATE, time, &[0x70, 0, 0, 0, 0, 0, 6, 1]);
    stream.packet(PRIVATE, None, &[0x70, 0, 0x81, 0, 0, 2, 3, 4]);
    // Of a China Video Disc.
    stream.packet(PRIVATE, time, &[1, 0, 5, 0, 4, 6]);
    // Teletext and DVB subtitles.
    stream.packet(PRIVATE, time, &[0x10, 2, 44]);
    stream.packet(PRIVATE, time, &[0x20, 0, 0x0f, 0x10, 0]);
    let mut reader = open(stream.data);
    let tracks: Vec<_> = reader.tracks()[1..]
        .iter()
        .map(|t| (t.id(), t.codec()))
        .collect();
    let expected = [
        (0xbd01, Codec::CvdSubtitle, vec![0, 5, 0, 4, 6]),
        (0xbd10, Codec::Teletext, vec![0x10, 2, 44]),
        (0xbd20, Codec::DvdSubtitle, vec![0, 4, 9, 9]),
        (0xbd21, Codec::DvdSubtitle, vec![0, 7, 0, 4, 1, 2, 3]),
        (0xbd70, Codec::SvcdSubtitle, vec![0, 6, 1, 2, 3, 4]),
        (0xbdff, Codec::DvbSubtitle, vec![0x20, 0, 0x0f, 0x10, 0]),
    ];
    let packets = packets(&mut reader);
    for (index, (id, codec, data)) in expected.into_iter().enumerate() {
        assert_eq!(tracks[index], (id, codec));
        assert_eq!(reader.tracks()[index + 1].kind(), TrackKind::Subtitle);
        let mut found = packets.iter().filter(|p| p.track == index + 1);
        let packet = found.next().unwrap();
        assert_eq!((&packet.data, packet.time), (&data, Some(1_000_000_000)));
        assert!(!packet.is_damaged && found.next().is_none());
    }
}

/// A subtitle that comes first after the start was searched.
#[test]
fn late_track() {
    let mut stream = ProgramStream::default();
    add_video(&mut stream, 0);
    for _ in 0..150 {
        stream.packet(0xbe, None, &[0xff; 60_000]);
    }
    add_video(&mut stream, 12);
    stream.packet(PRIVATE, Some(90_000), &[0x20, 0, 4, 9, 9]);
    for _ in 0..150 {
        stream.packet(0xbe, None, &[0xff; 60_000]);
    }
    add_video(&mut stream, 24);
    let mut reader = open(stream.data);
    assert_eq!(reader.tracks().len(), 1);
    let packets = packets(&mut reader);
    assert_eq!(reader.tracks()[1].codec(), Codec::DvdSubtitle);
    assert_eq!(packets.iter().filter(|p| p.track == 1).count(), 1);
}

#[test]
fn stream_map() {
    let mut stream = ProgramStream::default();
    stream.pack(0);
    // The language of the sound.
    let language = [0x0a, 4, b'p', b'o', b'r', 0];
    let mut map = vec![0xe0, 0xff, 0, 0, 0, 10, 3, SOUND, 0, 6];
    map.extend(language);
    map.extend([0; 4]);
    stream.data.extend([0, 0, 1, 0xbc, 0, map.len() as u8]);
    stream.data.extend(map);
    stream.packet(SOUND, Some(9000), &[mp2(1), mp2(2)].concat());
    let reader = open(stream.data);
    let track = &reader.tracks()[0];
    assert_eq!((track.id(), track.codec()), (0xc0, Codec::Mp3));
    assert_eq!(track.language(), Some("por"));
    assert_eq!(track.stream_type(), 3);
}

#[test]
fn encrypted_disc() {
    let mut stream = ProgramStream::default();
    stream.pack(0);
    for _ in 0..3 {
        let mut packet = pes(Some(9000), &[0x55; 200]);
        packet[3] = VIDEO;
        packet[6] |= 0x10;
        stream.data.extend(&packet);
    }
    let mut reader = open(stream.data);
    assert!(reader.tracks()[0].is_encrypted());
    assert_eq!(reader.tracks()[0].codec(), Codec::Mpeg2Video);
    assert_eq!(reader.next_packet().unwrap(), None);
}

/// After a hole, reading goes on with the next pack.
#[test]
fn damage() {
    let mut stream = ProgramStream::default();
    let mut packs = Vec::new();
    for number in 0..10 {
        packs.push(stream.data.len());
        let time = u64::from(number) * 4320;
        stream.pack(time);
        let data = [mp2(2 * number), mp2(2 * number + 1)].concat();
        stream.packet(SOUND, Some(time + 9000), &data);
    }
    let mut data = stream.data;
    // From the middle of one packet to the middle of another.
    data.drain(packs[3] + 130..packs[5] + 90);
    let packets = packets(&mut open(data));
    let numbers: Vec<u8> = packets.iter().map(|packet| packet.data[4]).collect();
    // Only the start of number 7 is there, together with something else.
    let expected: Vec<u8> = (0..8).chain(12..20).collect();
    assert_eq!(numbers, expected);
    for packet in packets {
        assert_eq!(packet.is_damaged, [6, 7].contains(&packet.data[4]));
        assert_eq!(packet.time, Some(i64::from(packet.data[4]) * 24_000_000));
    }
}

/// The sectors of a CD, each with a pack of 2048 bytes, and an empty one before
/// each.
fn sectors(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for part in data.chunks(2048) {
        for is_empty in [true, false] {
            let mut sector = vec![0xff; 12];
            (sector[0], sector[11]) = (0, 0);
            let kind = if is_empty { 0 } else { 0x62 };
            sector.extend([0, 2, 0, 2, 1, 1, kind, 15, 1, 1, kind, 15]);
            sector.extend(if is_empty { &[7; 2324][..] } else { part });
            sector.resize(2352, 0);
            out.extend(sector);
        }
    }
    out
}

#[test]
fn video_cd() {
    let data = fs::read("tests/data/mpeg1.mpg").unwrap();
    let mut reader = open(data.clone());
    let expected = packets(&mut reader);
    let sectors = sectors(&data);
    // As Windows copies it, and as other programs do.
    let mut header = b"RIFF\0\0\0\0CDXAfmt \x10\0\0\0".to_vec();
    header.extend([0; 16]);
    header.extend(b"data\0\0\0\0");
    for header in [&header[..], &[]] {
        let file = [header, &sectors].concat();
        assert_eq!(Format::detect(&file[..2048]), Some(Format::VideoCd));
        let mut cd = open(file);
        assert_eq!(cd.duration(), reader.duration());
        let found = packets(&mut cd);
        assert_eq!(found.len(), expected.len());
        for (found, expected) in found.iter().zip(&expected) {
            assert_eq!((found.time, &found.data), (expected.time, &expected.data));
            let sector = expected.offset / 2048 * 2 + 1;
            let offset = sector * 2352 + 24 + expected.offset % 2048;
            assert_eq!(found.offset, header.len() as u64 + offset);
        }
        cd.seek(1_000_000_000).unwrap();
        reader.seek(1_000_000_000).unwrap();
        let first = cd.next_packet().unwrap().unwrap();
        assert_eq!(first.data, reader.next_packet().unwrap().unwrap().data);
    }
    let error = Reader::open(std::io::Cursor::new(self::sectors(&[1; 50_000])));
    assert!(matches!(error, Err(Error::Unsupported(_))));
}

#[test]
fn video_without_container() {
    let mut data = Vec::new();
    for (index, kind) in "IBBPBBIBBPBB".chars().enumerate() {
        data.extend(picture(kind, index as u8));
    }
    assert_eq!(Format::detect(&data), Some(Format::MpegVideo));
    let mut reader = open(data.clone());
    assert_eq!(reader.duration(), Some(480_000_000));
    assert_eq!(reader.tracks()[0].codec(), Codec::Mpeg2Video);
    let all = packets(&mut reader);
    // The first picture comes before the two that are shown earlier.
    assert_eq!(frames(&all), ORDER);
    let joined: Vec<u8> = all.iter().flat_map(|p| p.data.clone()).collect();
    assert_eq!(joined, data);
    for packet in &all {
        assert!(data[packet.offset as usize..].starts_with(&packet.data));
    }
    for (time, index) in [(-1, 0), (0, 0), (319, 0), (320, 6), (9999, 6)] {
        reader.seek(time * 1_000_000).unwrap();
        assert_eq!(packets(&mut reader), all[index..], "{time}");
    }
}
