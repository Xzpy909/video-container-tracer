//! ASF files of FFmpeg, and files made by hand for what it does not write.

mod common;

use std::fs;

use common::{Asf, asf_object, crc32, guid, mp2, open, packets, utf16};
use video_container_tracer::{Codec, Error, Format, Packet, Reader, TrackKind};

const MS: i64 = 1_000_000;
const KEY: u8 = 128;
const PCM: u16 = 1;

fn times(packets: &[Packet], track: usize) -> Vec<i64> {
    let packets = packets.iter().filter(|packet| packet.track == track);
    packets.map(|packet| packet.time.unwrap() / MS).collect()
}

/// Video with a key every second in several data packets, and sound. Both have 25
/// objects per second.
fn simple(seconds: u32) -> Asf {
    let mut asf = Asf::default();
    asf.video(1, b"WMV2", &[]);
    asf.sound(2, PCM, 1, &[]);
    let mut keys = Vec::new();
    for number in 0..seconds * 25 {
        let time = number * 40;
        let count = number as u8;
        if number % 25 == 0 {
            keys.push((asf.data.len() / Asf::PACKET) as u32);
            asf.add(1 | KEY, count, time, &[count; 400]);
            asf.packet(&[(2, count, 50, 0, time, &[count; 50])]);
        } else {
            let sound = [count; 50];
            asf.packet(&[
                (1, count, 9, 0, time, &[count; 9]),
                (2, count, 50, 0, time, &sound),
            ]);
        }
    }
    asf.index = Some((1000, keys));
    asf
}

#[test]
fn clip() {
    let data = fs::read("tests/data/clip.wmv").unwrap();
    assert_eq!(Format::detect(&data[..2048]), Some(Format::Asf));
    let mut reader = open(data);
    assert_eq!(reader.format(), Format::Asf);
    let codecs: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    assert_eq!(codecs, [Codec::Wmv2, Codec::Wma2]);
    let info = reader.tracks()[0].video().unwrap();
    assert_eq!((info.width, info.height), (64, 48));
    let info = reader.tracks()[1].audio().unwrap();
    assert_eq!((info.sample_rate, info.channels), (48000, 1));
    let duration = reader.duration().unwrap() / MS;
    assert!((2000..2100).contains(&duration), "{duration}");
    let list = fs::read_to_string("tests/data/clip.wmv.packets").unwrap();
    let ours = packets(&mut reader);
    assert_eq!(ours.len(), list.lines().count());
    for track in 0..2 {
        let ours = ours.iter().filter(|packet| packet.track == track);
        let start = format!("{track} ");
        let theirs = list.lines().filter(|line| line.starts_with(&start));
        for (packet, line) in ours.zip(theirs) {
            let fields: Vec<&str> = line.split(' ').collect();
            assert_eq!((packet.time.unwrap() / MS).to_string(), fields[1]);
            assert_eq!(packet.data.len().to_string(), fields[3]);
            assert_eq!(packet.is_key, fields[4].starts_with('K'));
            assert_eq!(format!("{:08x}", crc32(&packet.data)), fields[5]);
        }
    }
}

#[test]
fn seeking_with_and_without_index() {
    let mut asf = simple(30);
    let first = asf.index.clone().unwrap();
    // Some programs count from the start of the preroll.
    let later = [&[0; 3], &first.1[..27]].concat();
    let mut results = Vec::new();
    for index in [
        None,
        Some(first),
        Some((1000, later)),
        Some((1000, vec![0; 30])),
    ] {
        asf.index = index;
        let mut reader = open(asf.write(30_000));
        assert_eq!(reader.duration(), Some(30_000 * MS));
        let all = packets(&mut reader);
        assert_eq!(times(&all, 0), (0..750).map(|n| n * 40).collect::<Vec<_>>());
        assert_eq!(times(&all, 1), times(&all, 0));
        for time in [-5, 0, 999, 1000, 1001, 17_777, 29_999, 40_000] {
            reader.select(&[0, 1]);
            reader.seek(time * MS).unwrap();
            let rest = packets(&mut reader);
            let key = time.clamp(0, 29_000) / 1000 * 1000;
            assert_eq!(times(&rest, 0)[0], key);
            assert_eq!(times(&rest, 1)[0], key);
            assert_eq!(rest.len() as i64, (30_000 - key) / 20);
            reader.select(&[1]);
            reader.seek(time * MS).unwrap();
            let sound = reader.next_packet().unwrap().unwrap();
            assert_eq!(sound.time, Some(time.clamp(0, 29_960) / 40 * 40 * MS));
        }
        results.push(all);
    }
    assert!(results.iter().all(|all| all == &results[0]));
}

/// WMV 9 with B-frames: the times are those of decoding.
#[test]
fn bidirectional_pictures() {
    // The headers start with the number of the picture. Then 1 is a P-frame, 01 an
    // I-frame and 00 a B-frame.
    let wmv9 = (b"WMV3", vec![0x4e, 0x29, 0x1a, 0x11], [0x10, 0x20, 0]);
    // The size is 64x48, and pictures are not interlaced. 110 is an I-frame, 0 a
    // P-frame and 10 a B-frame.
    let header = [0, 0, 0, 1, 0x0f, 0xca, 0, 0x01, 0xf0, 0x17, 0x80];
    let vc1 = (b"WVC1", header.to_vec(), [0xc0, 0, 0x80]);
    for (fourcc, config, [intra, predicted, bidirectional]) in [wmv9, vc1] {
        let write = |pictures: &[(u8, u32)]| {
            let mut asf = Asf::default();
            asf.video(1, fourcc, &config);
            for (number, &(kind, time)) in pictures.iter().enumerate() {
                let key = if kind == intra { KEY } else { 0 };
                asf.add(1 | key, number as u8, time, &[kind, 7]);
            }
            open(asf.write(400))
        };
        let kinds = [
            intra,
            predicted,
            bidirectional,
            bidirectional,
            intra,
            bidirectional,
        ];
        let stored = [0, 40, 80, 120, 160, 200];
        let pictures: Vec<_> = kinds.into_iter().zip(stored).collect();
        let mut reader = write(&pictures);
        assert_eq!(reader.tracks()[0].config(), Some(&config[..]));
        let found = packets(&mut reader);
        assert_eq!(times(&found, 0), [40, 160, 80, 120, 240, 200]);
        let decoded = found.iter().map(|p| p.decode_time.or(p.time).unwrap() / MS);
        assert!(decoded.eq(stored.map(i64::from)));
        // The second key is shown at 240 ms, although the file has it at 160.
        for (time, expected) in [(170, 40), (239, 40), (240, 240)] {
            reader.seek(time * MS).unwrap();
            let first = reader.next_packet().unwrap().unwrap();
            assert_eq!(first.time, Some(expected * MS), "{time}");
        }

        // Other programs write when they are shown.
        let shown = [0, 120, 40, 80, 200, 160];
        let pictures: Vec<_> = kinds.into_iter().zip(shown).collect();
        let found = packets(&mut write(&pictures));
        assert_eq!(times(&found, 0), shown.map(i64::from));
        assert!(found.iter().all(|packet| packet.decode_time.is_none()));

        // Without B-frames, nothing has to wait.
        let pictures = [(intra, 0), (predicted, 40), (predicted, 80)];
        let found = packets(&mut write(&pictures));
        assert_eq!(times(&found, 0), [0, 40, 80]);
    }
}

#[test]
fn protected_files() {
    let mut asf = simple(1);
    asf.header.extend(asf_object(
        "2211B3FB-BD23-11D2-B4B7-00A0C955FC6E",
        &[1, 0, 0, 0, 9],
    ));
    let mut reader = open(asf.write(1000));
    assert!(reader.tracks().iter().all(|track| track.is_encrypted()));
    assert_eq!(reader.tracks()[0].codec(), Codec::Wmv2);
    assert_eq!(reader.duration(), Some(1000 * MS));
    assert!(reader.next_packet().unwrap().is_none());
    reader.seek(500 * MS).unwrap();
    assert!(reader.next_packet().unwrap().is_none());

    // Only the sound is encrypted.
    let mut asf = Asf::default();
    asf.video(1, b"WMV1", &[]);
    asf.sound(0x8002, PCM, 1, &[]);
    asf.packet(&[(1 | KEY, 0, 1, 0, 0, &[5]), (2, 0, 1, 0, 0, &[6])]);
    let mut reader = open(asf.write(40));
    let encrypted: Vec<_> = reader.tracks().iter().map(|t| t.is_encrypted()).collect();
    assert_eq!(encrypted, [false, true]);
    let found = packets(&mut reader);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].data, [5]);
}

/// The language, the name, the shape of the pixels, how long each picture lasts,
/// and a stream that is only in the extension of the header.
#[test]
fn details() {
    let mut asf = Asf::default();
    asf.video(1, b"WMV2", &[]);
    let names = [utf16("en-us"), utf16("pt-BR")];
    let mut languages = vec![2, 0];
    for name in &names {
        languages.push(name.len() as u8);
        languages.extend(name);
    }
    let kind = "7C4346A9-EFE0-4BFC-B229-393EDE415C85";
    asf.extension.extend(asf_object(kind, &languages));
    let extended = |stream: u8, language: u8, name: &str, systems: &[u8], more: &[u8]| {
        let mut data = vec![0; 48];
        data.extend([stream, 0, language, 0]);
        data.extend([0; 8]);
        data.extend([1, 0, (systems.len() / 22) as u8, 0, 0, 0]);
        let name = utf16(name);
        data.extend((name.len() as u16).to_le_bytes());
        data.extend(name);
        data.extend(systems);
        data.extend(more);
        asf_object("14E6A5CB-C672-4332-8399-A96952065B5A", &data)
    };
    let mut systems = guid("D590DC20-07BC-436C-9CF7-F3BBFBF1A4DC");
    systems.extend([0xff, 0xff, 0, 0, 0, 0]);
    systems.extend(guid("C6BD9450-867F-4907-83A3-C77921B733AD"));
    systems.extend([2, 0, 0, 0, 0, 0]);
    asf.extension
        .extend(extended(1, 0, "Moonforge", &systems, &[]));
    let mut other = Asf::default();
    other.sound(2, PCM, 1, &[]);
    asf.extension.extend(extended(2, 1, "", &[], &other.header));
    let mut metadata = vec![2, 0];
    for (name, value) in [("AspectRatioX", 4), ("AspectRatioY", 3)] {
        let name = utf16(name);
        metadata.extend([0, 0, 1, 0, name.len() as u8, 0, 3, 0, 4, 0, 0, 0]);
        metadata.extend(name);
        metadata.extend([value, 0, 0, 0]);
    }
    let kind = "C5F8CBEA-5BAF-4877-8467-AA8C44FA4CCA";
    asf.extension.extend(asf_object(kind, &metadata));
    // A payload with 3 bytes for something else and 2 for the duration.
    let mut packet = vec![0x82, 0, 0, 0, 0x5d, 0, 0, 0, 0, 0, 0, 0x81, 0, 0, 0, 0, 0];
    packet.extend([15, 1, 0, 0, 0]);
    packet.extend((Asf::PREROLL + 80).to_le_bytes());
    packet.extend([3, 0, 1, 2, 3, 33, 0]);
    packet.resize(Asf::PACKET, 9);
    asf.data.extend(packet);
    let mut reader = open(asf.write(120));
    let [sound, video] = reader.tracks() else {
        panic!("wrong number of tracks");
    };
    assert_eq!((video.id(), sound.id()), (1, 2));
    assert_eq!(
        (video.language(), sound.language()),
        (Some("eng"), Some("por"))
    );
    assert_eq!((video.name(), sound.name()), (Some("Moonforge"), None));
    assert_eq!(video.video().unwrap().pixel_aspect, Some((4, 3)));
    assert_eq!(sound.codec(), Codec::Pcm);
    let packet = reader.next_packet().unwrap().unwrap();
    assert_eq!(
        (packet.time, packet.duration),
        (Some(80 * MS), Some(33 * MS))
    );
    assert_eq!(packet.data, [9]);
}

#[test]
fn sound() {
    let mut asf = Asf::default();
    // Frames of MP2 that start anywhere, and sound whose packets are mixed.
    asf.sound(1, 0x50, 1, &[]);
    asf.sound(2, PCM, 4, &[2, 4, 0, 2, 0, 1, 0, 0]);
    let frames: Vec<u8> = (0..10).flat_map(mp2).collect();
    for (number, part) in frames.chunks(120).enumerate() {
        asf.packet(&[
            (1, number as u8, part.len(), 0, number as u32 * 30, part),
            (2, number as u8, 8, 0, number as u32, b"AaCcBbDd"),
        ]);
    }
    let mut reader = open(asf.write(240));
    let found = packets(&mut reader);
    let sound: Vec<_> = found.iter().filter(|packet| packet.track == 0).collect();
    assert_eq!(sound.len(), 10);
    for (number, packet) in (0..).zip(&sound) {
        assert_eq!(packet.data, mp2(number as u8));
        assert_eq!(packet.duration, Some(24 * MS));
    }
    let mixed: Vec<_> = found.iter().filter(|packet| packet.track == 1).collect();
    assert_eq!(mixed.len(), 8);
    assert!(mixed.iter().all(|packet| packet.data == b"AaBbCcDd"));
    assert_eq!(mixed[0].duration, Some(MS));
}

#[test]
fn damaged_packets() {
    let data = simple(4).write(4000);
    let all = packets(&mut open(data.clone()));
    let start = all[0].offset as usize;
    // One in the middle of the second key picture.
    let key = all.iter().filter(|p| p.track == 0).nth(25).unwrap();
    let middle = key.offset as usize + Asf::PACKET;
    let mut damaged = data.clone();
    damaged[middle..middle + 50].fill(0xff);
    let found = packets(&mut open(damaged));
    assert_eq!(found.len(), all.len());
    let broken: Vec<_> = found.iter().filter(|packet| packet.is_damaged).collect();
    assert_eq!(broken.len(), 1);
    assert_eq!(broken[0].data, key.data[..150]);
    // Something was removed or added, so that packets are at other places.
    for change in [-70, 70] {
        let mut damaged = data.clone();
        if change < 0 {
            damaged.drain(start + 2050..start + 2120);
        } else {
            let more = [7; 70];
            damaged.splice(start + 2050..start + 2050, more);
        }
        let mut reader = open(damaged);
        let found = packets(&mut reader);
        assert!(found.len() + 4 >= all.len(), "{} {change}", found.len());
        let last = found.last().unwrap();
        assert_eq!(last.data, all.last().unwrap().data);
        reader.seek(2500 * MS).unwrap();
        assert_eq!(reader.next_packet().unwrap().unwrap().time, Some(2000 * MS));
    }
}

#[test]
fn interrupted_recording() {
    let mut asf = simple(4);
    asf.index = None;
    // The first time is not 0, because it was recorded in the middle.
    asf.is_broadcast = true;
    let first = asf.data.len() / 2;
    asf.data.drain(..first.next_multiple_of(Asf::PACKET));
    let mut data = asf.write(0);
    let kind = guid("75B22636-668E-11CF-A6D9-00AA0062CE6C");
    let at = data.windows(16).position(|window| window == kind);
    // The sizes were not written.
    data[at.unwrap() + 16..][..8].fill(0);
    data.truncate(data.len() - 100);
    let mut reader = open(data);
    let found = packets(&mut reader);
    let times = times(&found, 1);
    assert_eq!(times[0], 0);
    let end = found.iter().filter_map(|packet| packet.time).max();
    let duration = reader.duration().unwrap();
    assert!((end.unwrap()..end.unwrap() + 40 * MS).contains(&duration));
    reader.seek(1200 * MS).unwrap();
    let first = reader.next_packet().unwrap().unwrap();
    assert!(first.is_key && first.time.unwrap() <= 1200 * MS);
}

#[test]
fn errors() {
    let mut asf = simple(1);
    asf.header.clear();
    let result = Reader::open(std::io::Cursor::new(asf.write(1000)));
    assert!(matches!(result, Err(Error::Invalid(_))));
    // Commands for the player are neither video nor sound.
    let kind = "59DACFC0-59E6-11D0-A3AC-00A0C90348F6";
    asf.header = Asf::properties(kind, 1, &[], &[]);
    let mut reader = open(asf.write(1000));
    assert_eq!(reader.tracks()[0].kind(), TrackKind::Other);
    reader.seek(500 * MS).unwrap();
    let first = reader.next_packet().unwrap().unwrap();
    assert_eq!(first.time, Some(520 * MS));
}
