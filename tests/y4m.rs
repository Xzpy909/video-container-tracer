//! Y4M files of FFmpeg, and files made by hand.

mod common;

use std::fs;

use common::{crc32, open, packets};
use video_container_tracer::{Codec, Format, Packet};

const MS: i64 = 1_000_000;

#[test]
fn clip() {
    let data = fs::read("tests/data/clip.y4m").unwrap();
    assert_eq!(Format::detect(&data[..2048]), Some(Format::Y4m));
    let mut reader = open(data);
    let [track] = reader.tracks() else {
        panic!("wrong number of tracks");
    };
    assert_eq!(track.codec(), Codec::Uncompressed);
    assert_eq!(track.fourcc(), Some(*b"411P"));
    assert!(track.config().unwrap().starts_with(b"YUV4MPEG2 W64 H48 "));
    let info = track.video().unwrap();
    assert_eq!((info.width, info.height), (64, 48));
    assert_eq!(info.pixel_aspect, Some((4, 3)));
    assert_eq!(reader.duration(), Some(200 * MS));
    let list = fs::read_to_string("tests/data/clip.y4m.packets").unwrap();
    let all = packets(&mut reader);
    assert_eq!(all.len(), list.lines().count());
    for (packet, line) in all.iter().zip(list.lines()) {
        let fields: Vec<&str> = line.split(' ').collect();
        let time = fields[1].parse::<i64>().unwrap() * 40 * MS;
        assert_eq!(packet.time, Some(time));
        assert_eq!(packet.duration, Some(40 * MS));
        assert_eq!(packet.data.len().to_string(), fields[3]);
        assert_eq!(format!("{:08x}", crc32(&packet.data)), fields[5]);
        assert!(packet.is_key && !packet.is_damaged);
    }
}

/// A file with 2x2 pixels, 10 pictures per second and these lines before pictures.
fn file(lines: &[&str]) -> Vec<u8> {
    let mut data = b"YUV4MPEG2 W2 H2 F10:1 C420jpeg\n".to_vec();
    for (number, line) in (1..).zip(lines) {
        data.extend(line.as_bytes());
        data.extend([number; 6]);
    }
    data
}

/// The time of each picture in milliseconds, its first byte, and whether it is damaged.
fn summary(packets: &[Packet]) -> Vec<(i64, u8, bool)> {
    let packet = |packet: &Packet| {
        let time = packet.time.unwrap() / MS;
        (time, packet.data[0], packet.is_damaged)
    };
    packets.iter().map(packet).collect()
}

#[test]
fn seeking() {
    let equal = file(&["FRAME\n"; 7]);
    // Lines of different lengths.
    let line = ["FRAME\n", "FRAME Ip\n", "FRAME\n", "FRAME Xfoo=1\n"];
    let different = file(&[&line[..], &line[..3]].concat());
    for data in [equal, different] {
        let mut reader = open(data);
        assert_eq!(reader.duration(), Some(700 * MS));
        let all = packets(&mut reader);
        let expected = (0..7).map(|number| (i64::from(number) * 100, number + 1, false));
        assert_eq!(summary(&all), expected.collect::<Vec<_>>());
        for (time, first) in [(-5, 0), (0, 0), (99, 0), (100, 1), (555, 5), (9999, 6)] {
            reader.seek(time * MS).unwrap();
            assert!(packets(&mut reader) == all[first..], "{time}");
        }
        reader.select(&[]);
        reader.seek(0).unwrap();
        assert_eq!(reader.next_packet().unwrap(), None);
    }
}

#[test]
fn damage() {
    let good = file(&["FRAME\n"; 7]);
    let at = |number: usize| 31 + number * 12;

    // Cut off in a picture, and in the line before it.
    let found = packets(&mut open(good[..at(3) + 8].to_vec()));
    let expected = [(0, 1, false), (100, 2, false), (200, 3, false)];
    assert_eq!(summary(&found[..3]), expected);
    assert_eq!(summary(&found[3..]), [(300, 4, true)]);
    let mut reader = open(good[..at(3) + 4].to_vec());
    assert_eq!(summary(&packets(&mut reader)), expected);
    assert_eq!(reader.duration(), Some(300 * MS));

    // Something is missing in a picture.
    let data = [&good[..at(2) + 8], &good[at(3)..]].concat();
    let found = packets(&mut open(data));
    assert_eq!(found.len(), 7);
    assert_eq!(
        summary(&found[1..4])[1..],
        [(200, 3, true), (300, 4, false)]
    );

    // The line before a picture is damaged.
    let mut data = good.clone();
    data[at(2)] = b'x';
    let mut reader = open(data);
    let found = packets(&mut reader);
    assert_eq!(summary(&found[1..3]), [(100, 2, false), (300, 4, false)]);
    assert_eq!(found.len(), 6);
    reader.seek(250 * MS).unwrap();
    assert!(packets(&mut reader) == found[1..]);

    // Two files after each other.
    let found = packets(&mut open([&good[..], &good].concat()));
    assert_eq!(found.len(), 14);
    assert_eq!(summary(&found[7..8]), [(700, 1, false)]);

    let mut reader = open(good[..at(0)].to_vec());
    assert_eq!(reader.duration(), None);
    assert_eq!(packets(&mut reader).len(), 0);
}
