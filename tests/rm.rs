//! RealMedia files of FFmpeg, and files made by hand for what it does not write.

mod common;

use std::fs;

use common::{Rm, crc32, open, packets};
use video_container_tracer::{Codec, Error, Format, Packet, Reader, TrackKind};

const MS: i64 = 1_000_000;
const VIDEO: &str = "video/x-pn-realvideo";
const SOUND: &str = "audio/x-pn-realaudio";
/// The version of the bitstream and the number of samples per frame.
const COOK: [u8; 8] = [1, 0, 0, 1, 0, 20, 0, 20];

fn times(packets: &[Packet], track: usize) -> Vec<i64> {
    let packets = packets.iter().filter(|packet| packet.track == track);
    packets.map(|packet| packet.time.unwrap() / MS).collect()
}

fn codecs(reader: &common::File) -> Vec<Codec> {
    reader.tracks().iter().map(|track| track.codec()).collect()
}

/// A packet with a whole picture of RealVideo 9: 0 is a key picture, 2 refers to an
/// earlier one, and 3 to a later one too.
fn picture(kind: u32, time: u32, content: u8) -> Vec<u8> {
    let header = (kind << 29 | (time % 8192) << 6).to_be_bytes();
    [&[0x40, 1][..], &header, &[content; 20]].concat()
}

/// The packets of a group of 4 with 2 frames each, whose contents are their numbers
/// from `first` on.
fn group(first: u8) -> [[u8; 20]; 4] {
    // Even packets come first, then odd ones.
    [[0, 4], [2, 6], [1, 5], [3, 7]].map(|[one, two]| {
        let mut packet = [first + one; 20];
        packet[10..].fill(first + two);
        packet
    })
}

fn cook() -> Vec<u8> {
    Rm::sound(b"cook", b"genr", [4, 20, 10], &COOK)
}

/// 25 pictures per second with a key every second, and sound in groups of 20 ms.
fn simple(seconds: u32, start: u32) -> Rm {
    let mut rm = Rm::default();
    rm.stream(0, VIDEO, &Rm::video(b"RV40"));
    rm.stream(1, SOUND, &cook());
    for number in 0..seconds * 25 {
        let time = number * 40;
        let kind = if number % 25 == 0 { 0 } else { 2 };
        let data = [&picture(kind, time, number as u8)[..], &[0; 300]].concat();
        rm.add(0, start + time, kind == 0, &data);
        for half in [0, 20] {
            for (row, data) in group(0).iter().enumerate() {
                rm.add(1, start + time + half, row == 0, data);
            }
        }
    }
    rm
}

#[test]
fn clip() {
    let data = fs::read("tests/data/clip.rm").unwrap();
    assert_eq!(Format::detect(&data[..2048]), Some(Format::RealMedia));
    let mut reader = open(data);
    assert_eq!(reader.format(), Format::RealMedia);
    assert_eq!(codecs(&reader), [Codec::Rv20, Codec::Ac3]);
    let info = reader.tracks()[0].video().unwrap();
    assert_eq!((info.width, info.height), (64, 48));
    let info = reader.tracks()[1].audio().unwrap();
    assert_eq!((info.sample_rate, info.channels), (48000, 1));
    let duration = reader.duration().unwrap() / MS;
    assert!((2000..2100).contains(&duration), "{duration}");
    let list = fs::read_to_string("tests/data/clip.rm.packets").unwrap();
    let ours = packets(&mut reader);
    assert_eq!(ours.len(), list.lines().count());
    for track in 0..2 {
        let ours = ours.iter().filter(|packet| packet.track == track);
        let start = format!("{track} ");
        let theirs = list.lines().filter(|line| line.starts_with(&start));
        for (packet, line) in ours.zip(theirs) {
            let fields: Vec<&str> = line.split(' ').collect();
            let expected: i64 = fields[1].parse().unwrap();
            let time = packet.time.unwrap() / MS;
            assert!((time - expected).abs() <= 1, "{time} {line}");
            assert_eq!(packet.data.len().to_string(), fields[3]);
            assert_eq!(packet.is_key, fields[4].starts_with('K'));
            assert_eq!(format!("{:08x}", crc32(&packet.data)), fields[5]);
        }
    }
}

#[test]
fn what_the_headers_say() {
    let mut rm = Rm::default();
    rm.stream(3, VIDEO, &Rm::video(b"RV30"));
    rm.stream(4, SOUND, &cook());
    rm.stream(5, "logical-fileinfo", &[1, 2, 3]);
    rm.stream(6, "application/x-calypso", &[1, 2, 3]);
    rm.add(6, 0, true, b"Whiplash");
    let mut reader = open(rm.write());
    let [video, sound, other] = reader.tracks() else {
        panic!("wrong number of tracks");
    };
    assert_eq!((video.id(), video.codec()), (3, Codec::Rv30));
    assert_eq!(video.name(), Some("Moonforge"));
    assert_eq!(video.mime_type(), Some(VIDEO));
    assert_eq!(video.config().map(<[u8]>::len), Some(8));
    assert_eq!((sound.id(), sound.codec()), (4, Codec::Cook));
    assert_eq!(sound.config(), Some(&COOK[..]));
    assert_eq!((other.id(), other.codec()), (6, Codec::Other));
    assert_eq!(other.kind(), TrackKind::Other);
    assert_eq!(other.mime_type(), Some("application/x-calypso"));
    let packets = packets(&mut reader);
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].data, b"Whiplash");
}

/// Live recordings do not start at 0.
#[test]
fn seeking() {
    for start in [0, 4_000_000_000] {
        let mut reader = open(simple(30, start).write());
        assert_eq!(reader.duration(), Some(30_000 * MS));
        let all = packets(&mut reader);
        assert_eq!(times(&all, 0), (0..750).map(|n| n * 40).collect::<Vec<_>>());
        // 8 frames of 2.5 ms in each group.
        assert_eq!(all.iter().filter(|p| p.track == 1).count(), 750 * 2 * 8);
        for time in [-5, 0, 999, 1000, 1001, 17_777, 29_999, 40_000] {
            reader.select(&[0, 1]);
            reader.seek(time * MS).unwrap();
            let rest = packets(&mut reader);
            let key = time.clamp(0, 29_000) / 1000 * 1000;
            for track in 0..2 {
                assert_eq!(times(&rest, track)[0], key);
                let of_track = |packet: &&Packet| packet.track == track;
                let rest: Vec<_> = rest.iter().filter(of_track).collect();
                let all: Vec<_> = all.iter().filter(of_track).collect();
                assert!(all.ends_with(&rest), "{track} {time}");
            }
            reader.select(&[1]);
            reader.seek(time * MS).unwrap();
            let sound = reader.next_packet().unwrap().unwrap();
            let frame = (time * MS).clamp(0, 29_997 * MS + MS / 2) / (MS * 5 / 2);
            assert_eq!(sound.time, Some(frame * MS * 5 / 2), "{time}");
        }
    }
}

/// The time of pictures that are shown earlier is only in the pictures.
#[test]
fn bidirectional_pictures() {
    let mut rm = Rm::default();
    rm.stream(0, VIDEO, &Rm::video(b"RV40"));
    let pictures = [(0, 0), (2, 120), (3, 40), (3, 80), (0, 200), (3, 160)];
    let mut last = 0;
    for (index, &(kind, time)) in pictures.iter().enumerate() {
        last = if kind == 3 { last + 1 } else { time };
        rm.add(0, last, index % 2 == 0, &picture(kind, time + 8000, 0));
    }
    let mut reader = open(rm.write());
    assert_eq!(reader.duration(), Some(240 * MS));
    let all = packets(&mut reader);
    assert_eq!(times(&all, 0), [0, 120, 40, 80, 200, 160]);
    // The packets are wrong about the keys.
    let keys: Vec<_> = all.iter().map(|packet| packet.is_key).collect();
    assert_eq!(keys, [true, false, false, false, true, false]);
    reader.seek(160 * MS).unwrap();
    assert_eq!(times(&packets(&mut reader), 0).len(), 6);
    reader.seek(200 * MS).unwrap();
    assert_eq!(times(&packets(&mut reader), 0), [200, 160]);
}

/// A packet that gets lost only takes some frames with it.
#[test]
fn sound_in_groups() {
    let mut rm = Rm::default();
    rm.stream(0, SOUND, &cook());
    for number in 0..4 {
        for (row, data) in group(8 * number).iter().enumerate() {
            if (number, row) != (1, 3) {
                rm.add(0, u32::from(number) * 20, row == 0, data);
            }
        }
    }
    let mut reader = open(rm.write());
    assert_eq!(reader.duration(), Some(80 * MS));
    let all = packets(&mut reader);
    let numbers: Vec<_> = all.iter().map(|packet| packet.data[0]).collect();
    let expected = (0..32).filter(|number| ![11, 15].contains(number));
    assert_eq!(numbers, expected.collect::<Vec<_>>());
    for packet in &all {
        let number = packet.data[0];
        assert_eq!(packet.data, [number; 10]);
        assert_eq!(packet.time, Some(i64::from(number) * MS * 5 / 2));
        assert_eq!(packet.duration, Some(MS * 5 / 2));
        assert_eq!(packet.is_damaged, number / 8 == 1);
    }
}

/// Recordings of streams have parts that play at the same time, and streams whose
/// bit rate changes.
#[test]
fn recordings_of_streams() {
    let mut rm = Rm::default();
    let small = Rm::video(b"RV30");
    let large = Rm::video(b"RV40");
    // Two rules for each bit rate. The last one is not in the data.
    let headers = [small.clone(), large, Rm::video(b"RV20")];
    let header = Rm::several(&[0, 0, 1, 1, 2, 2], &headers);
    rm.stream(0, VIDEO, &header);
    rm.stream(1, SOUND, &Rm::several(&[0, 0, 1, 1], &[cook(), cook()]));
    rm.stream(2, VIDEO, &small);
    let whole = |content: u8| [0x40, 1, 0, 0, 0, 0, content];
    for number in 0..10 {
        let rule = if number == 0 { 0 } else { 1 };
        rm.add_with_rule(0, number * 100, rule, &whole(1));
    }
    rm.part();
    for number in 0..50 {
        for (row, data) in group(0).iter().enumerate() {
            let rule = 2 * (number / 25) + u32::from(row > 0);
            rm.add_with_rule(1, number * 20, rule as u16, data);
        }
    }
    rm.part();
    for number in 0..5 {
        rm.add_with_rule(0, number * 200, 2, &picture(0, number * 200, 2));
    }
    let mut reader = open(rm.write());
    assert_eq!(codecs(&reader), [Codec::Rv30, Codec::Rv40, Codec::Cook]);
    assert_eq!(reader.duration(), Some(1000 * MS));
    let all = packets(&mut reader);
    assert_eq!(times(&all, 0), (0..10).map(|n| n * 100).collect::<Vec<_>>());
    assert_eq!(times(&all, 1), [0, 200, 400, 600, 800]);
    assert_eq!(times(&all, 2).len(), 400);
    // They are read side by side.
    for (index, packet) in all.iter().enumerate() {
        let later = all[index..].iter().map(|packet| packet.time);
        assert!(later.min().unwrap() >= packet.time.map(|time| time - 20 * MS));
    }
    reader.select(&[1, 2]);
    reader.seek(650 * MS).unwrap();
    let rest = packets(&mut reader);
    assert_eq!(times(&rest, 1), [600, 800]);
    assert_eq!((times(&rest, 2)[0], times(&rest, 2).len()), (600, 160));
}

#[test]
fn damaged_files() {
    let whole = simple(4, 0).write();
    let all = packets(&mut open(whole.clone()));
    // Something in the middle is overwritten.
    let mut data = whole.clone();
    let middle = data.len() / 2;
    data[middle..middle + 700].fill(0xff);
    let found = packets(&mut open(data));
    assert!(found.len() > all.len() * 9 / 10 && found.len() < all.len());
    let same = |packet: &&Packet| !packet.is_damaged;
    assert!(found.iter().filter(same).all(|packet| all.contains(packet)));

    // The file ends in the middle.
    let mut reader = open(whole[..middle].to_vec());
    let duration = reader.duration().unwrap() / MS;
    assert!((1900..2100).contains(&duration), "{duration}");
    let found = packets(&mut reader);
    assert!(found.iter().filter(same).all(|packet| all.contains(packet)));

    for size in [4, 20, 60, 200] {
        let result = Reader::open(std::io::Cursor::new(whole[..size].to_vec()));
        assert!(!matches!(result, Ok(_) | Err(Error::Io(_))), "{size}");
    }
}

/// Files with only sound have no packets with times.
#[test]
fn files_with_only_sound() {
    let header = cook();
    let mut data = header.clone();
    for number in 0..100 {
        data.extend(group(number).concat());
    }
    assert_eq!(Format::detect(&data), Some(Format::RealMedia));
    let mut reader = open(data);
    assert_eq!(codecs(&reader), [Codec::Cook]);
    assert_eq!(reader.duration(), Some(2000 * MS));
    let all = packets(&mut reader);
    assert_eq!(all.len(), 800);
    for (index, packet) in all.iter().enumerate() {
        assert_eq!(packet.time, Some(index as i64 * MS * 5 / 2));
        assert_eq!(usize::from(packet.data[0]), index / 8 + index % 8);
    }
    reader.seek(1003 * MS).unwrap();
    assert_eq!(packets(&mut reader), all[401..]);

    // The oldest kind: 20 bytes for each 20 ms.
    let mut data = b".ra\xfd\0\x03\0\x0a".to_vec();
    data.extend([0; 10]);
    data.extend((0..=255).flat_map(|number| [number; 20]));
    let mut reader = open(data);
    assert_eq!(codecs(&reader), [Codec::Ra144]);
    assert_eq!(reader.duration(), Some(256 * 20 * MS));
    let all = packets(&mut reader);
    assert_eq!(times(&all, 0), (0..256).map(|n| n * 20).collect::<Vec<_>>());
    assert!((0..=255).all(|n| all[usize::from(n)].data == [n; 20]));
}
