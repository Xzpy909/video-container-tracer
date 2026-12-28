//! Reads streams made by hand, for what FFmpeg does not write.

mod common;

use common::{Stream, mp2, open, packets, pat, pes, pes_with_extension, pmt};
use video_container_tracer::{Codec, Error, Reader, SubtitlePageKind, TrackKind};

const AUDIO: u16 = 0x101;
const OTHER: u16 = 0x102;

/// Sound with a PES packet for every two frames.
fn add_sound(stream: &mut Stream, pid: u16, count: u8) {
    for number in 0..count {
        let data = [mp2(2 * number), mp2(2 * number + 1)].concat();
        let time = 90_000 + u64::from(number) * 4320;
        stream.add(pid, &pes(Some(time), &data));
    }
}

#[test]
fn times_of_sound() {
    let mut stream = Stream::new(&[(3, AUDIO, &[])]);
    add_sound(&mut stream, AUDIO, 10);
    let mut reader = stream.open();
    assert_eq!(reader.duration(), Some(480_000_000));
    let packets = packets(&mut reader);
    assert_eq!(packets.len(), 20);
    for (number, packet) in (0..).zip(&packets) {
        assert_eq!(packet.time, Some(i64::from(number) * 24_000_000));
        assert_eq!(packet.duration, Some(24_000_000));
        assert_eq!(packet.data, mp2(number));
    }
}

#[test]
fn frames_over_several_pes_packets() {
    let sound: Vec<u8> = (0..20).flat_map(mp2).collect();
    for size in [1, 50, 95, 96, 97, 200, 500] {
        let mut stream = Stream::new(&[(3, AUDIO, &[])]);
        for part in sound.chunks(size) {
            stream.add(AUDIO, &pes(None, part));
        }
        let packets = packets(&mut stream.open());
        let data: Vec<_> = packets.into_iter().map(|packet| packet.data).collect();
        assert!(data == (0..20).map(mp2).collect::<Vec<_>>(), "{size}");
    }
}

#[test]
fn lost_packets() {
    let mut stream = Stream::new(&[
        (3, AUDIO, &[]),
        (0x90, OTHER, &[5, 4, b'H', b'D', b'M', b'V']),
    ]);
    let start = stream.data.len();
    add_sound(&mut stream, AUDIO, 3);
    // Two packets for each part of the sound. Without the second one of the
    // first part, one frame is lost.
    let mut damaged = stream.data.clone();
    damaged.drain(start + 188..start + 376);
    let found: Vec<_> = packets(&mut open(damaged))
        .iter()
        .map(|p| p.data[5])
        .collect();
    assert_eq!(found, [0, 2, 3, 4, 5]);
    // A packet that is there twice changes nothing.
    let mut double = stream.data.clone();
    let packet = double[start..start + 188].to_vec();
    double.splice(start..start, packet);
    assert_eq!(packets(&mut open(double)).len(), 6);

    let mut stream = Stream::new(&[(0x59, OTHER, &[0x59, 0]), (6, AUDIO, &[0x59, 0])]);
    let start = stream.data.len();
    for number in 0..3 {
        stream.add(AUDIO, &pes(Some(number), &[number as u8; 500]));
    }
    stream.data.drain(start + 188..start + 376);
    let found = packets(&mut stream.open());
    let damaged: Vec<_> = found.iter().map(|p| p.is_damaged).collect();
    assert_eq!(damaged, [true, false, false]);
}

#[test]
fn subtitles_and_languages() {
    let teletext = [
        0x56,
        10,
        b'p',
        b'o',
        b'r',
        2 << 3,
        0x88,
        b'e',
        b'n',
        b'g',
        5 << 3 | 1,
        0x99,
    ];
    let dvb = [0x59, 8, b'P', b'O', b'R', 0x20, 0, 3, 0, 4];
    let described = [0x0a, 4, b'p', b'o', b'r', 3];
    let stream = Stream::new(&[
        (6, 0x201, &teletext),
        (6, 0x202, &dvb),
        (3, 0x203, &described),
    ]);
    let reader = stream.open();
    let [teletext, dvb, sound] = reader.tracks() else {
        panic!("wrong number of tracks");
    };
    assert_eq!(teletext.codec(), Codec::Teletext);
    assert_eq!(teletext.kind(), TrackKind::Subtitle);
    let [first, second] = teletext.subtitle_pages() else {
        panic!("wrong number of pages");
    };
    assert_eq!((first.number, first.kind), (888, SubtitlePageKind::Normal));
    assert_eq!(first.language.as_deref(), Some("por"));
    assert_eq!(
        (second.number, second.kind),
        (199, SubtitlePageKind::HearingImpaired)
    );
    assert!(!teletext.is_for_hearing_impaired());

    assert_eq!(dvb.codec(), Codec::DvbSubtitle);
    assert_eq!(dvb.language(), Some("por"));
    assert!(dvb.is_for_hearing_impaired());
    let page = &dvb.subtitle_pages()[0];
    assert_eq!((page.number, page.ancillary), (3, Some(4)));

    assert_eq!(sound.language(), Some("por"));
    assert!(sound.is_for_visual_impaired());
    assert_eq!(sound.descriptors()[0].data, b"por\x03");
}

/// A frame of AC-3 with 32 kbit/s, and an access unit of TrueHD.
fn ac3() -> Vec<u8> {
    let mut frame = vec![0; 128];
    frame[..7].copy_from_slice(&[0x0b, 0x77, 0, 0, 0, 0x40, 0x40]);
    frame
}

fn true_hd(is_key: bool) -> Vec<u8> {
    let mut unit = vec![0; 60];
    unit[1] = 30;
    if is_key {
        // 48 kHz, stereo and center with LFE.
        unit[4..12].copy_from_slice(&[0xf8, 0x72, 0x6f, 0xba, 0, 3, 0x80, 0]);
    }
    unit
}

#[test]
fn ac3_in_true_hd() {
    let mut stream = Stream::new(&[(0x83, AUDIO, &[])]);
    for number in 0..4 {
        let time = 90_000 + number * 300;
        let units = [true_hd(number % 2 == 0), true_hd(false)].concat();
        stream.add(AUDIO, &pes_with_extension(time, 0x72, &units));
        stream.add(AUDIO, &pes_with_extension(time, 0x76, &ac3()));
    }
    let mut reader = stream.open();
    let codecs: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    assert_eq!(codecs, [Codec::TrueHd, Codec::Ac3]);
    assert_eq!(reader.tracks()[0].id(), reader.tracks()[1].id());
    let audio = reader.tracks()[0].audio().unwrap();
    assert_eq!((audio.channels, audio.sample_rate), (4, 48000));
    let packets = packets(&mut reader);
    let keys: Vec<_> = packets
        .iter()
        .filter(|p| p.track == 0)
        .map(|p| p.is_key)
        .collect();
    assert_eq!(keys, [true, false, false, false, true, false, false, false]);
    assert_eq!(packets.iter().filter(|p| p.track == 1).count(), 4);
    reader.select(&[1]);
    reader.seek(0).unwrap();
    assert_eq!(common::packets(&mut reader).len(), 4);
}

#[test]
fn extensions_of_sound() {
    // E-AC-3 with a dependent substream, 16 bytes each.
    let part = |kind: u8| {
        let mut part = vec![0; 16];
        part[..6].copy_from_slice(&[0x0b, 0x77, kind << 6, 7, 0x3f, 0x80]);
        part
    };
    let frame = [part(0), part(1)].concat();
    let mut stream = Stream::new(&[(0x87, AUDIO, &[])]);
    stream.add(AUDIO, &pes(Some(0), &frame.repeat(5)));
    let packets = packets(&mut stream.open());
    assert_eq!(packets.len(), 5);
    assert!(packets.iter().all(|packet| packet.data == frame));
    assert_eq!(packets[1].time, Some(32_000_000));

    // DTS with a core of 96 bytes and an extension of 32, and the extension alone.
    let mut core = vec![0; 96];
    core[..9].copy_from_slice(&[0x7f, 0xfe, 0x80, 1, 0xfc, 0x3c, 0x05, 0xf0, 0xb4]);
    let mut extension = vec![0; 32];
    // 12 bytes of header, and 512 samples at 48 kHz.
    extension[..10].copy_from_slice(&[0x64, 0x58, 0x20, 0x25, 0, 1, 0x60, 0x03, 0xf8, 0]);
    let both = [core, extension.clone()].concat();
    for frame in [both, extension] {
        let mut stream = Stream::new(&[(0x8a, AUDIO, &[])]);
        stream.add(AUDIO, &pes(Some(0), &frame.repeat(5)));
        let packets = common::packets(&mut stream.open());
        assert_eq!(packets.len(), 5);
        assert!(packets.iter().all(|packet| packet.data == frame));
        assert_eq!(packets[1].time, Some(10_666_667));
    }
}

#[test]
fn tracks_that_appear_later() {
    let mut stream = Stream::new(&[(3, AUDIO, &[])]);
    add_sound(&mut stream, AUDIO, 10);
    stream.add(0x100, &pmt(1, &[(3, AUDIO, &[]), (4, OTHER, &[])]));
    add_sound(&mut stream, OTHER, 10);
    let end = stream.data.len();
    add_sound(&mut stream, AUDIO, 1);
    // Enough that it is not found when the file is opened.
    let mut long = stream.data[..376].to_vec();
    let null = [&[0x47, 0x1f, 0xff, 0x10][..], &[0; 184]].concat();
    let middle = 376 + 20 * 188;
    long.extend(&stream.data[376..middle]);
    long.extend(null.repeat(12_000));
    long.extend(&stream.data[middle..end]);
    long.extend(null.repeat(12_000));
    long.extend(&stream.data[end..]);
    let mut reader = open(long.clone());
    assert_eq!(reader.tracks().len(), 1);
    let found = packets(&mut reader);
    assert_eq!(reader.tracks().len(), 2);
    assert_eq!(found.iter().filter(|p| p.track == 1).count(), 20);

    // Only what was selected is returned.
    let mut reader = open(long);
    reader.select(&[0]);
    assert!(packets(&mut reader).iter().all(|p| p.track == 0));
}

#[test]
fn several_programs() {
    let mut stream = Stream::default();
    stream.add(0, &pat(&[(1, 0x100), (2, 0x110)]));
    stream.add(0x100, &pmt(1, &[(3, AUDIO, &[])]));
    // The second one shares the sound of the first.
    stream.add(0x110, &pmt(2, &[(3, AUDIO, &[]), (3, OTHER, &[])]));
    add_sound(&mut stream, AUDIO, 3);
    for number in 0..3 {
        stream.add(OTHER, &pes(Some(9_000_000 + number * 2160), &mp2(0)));
    }
    let mut reader = stream.open();
    let programs: Vec<_> = reader.tracks().iter().map(|t| t.program()).collect();
    assert_eq!(programs, [1, 2]);
    assert_eq!(reader.programs()[1].start_time, Some(9_000_000));
    // Each program has its own clock.
    let found = packets(&mut reader);
    for track in 0..2 {
        let first = found.iter().find(|p| p.track == track).unwrap();
        assert_eq!(first.time, Some(0));
    }
}

#[test]
fn without_a_list_of_programs() {
    let mut stream = Stream::new(&[(3, AUDIO, &[])]);
    add_sound(&mut stream, AUDIO, 3);
    let mut reader = open(stream.data[188..].to_vec());
    assert_eq!(packets(&mut reader).len(), 6);
}

#[test]
fn encrypted_parts() {
    let mut stream = Stream::new(&[(3, AUDIO, &[])]);
    let start = stream.data.len();
    add_sound(&mut stream, AUDIO, 4);
    let mut data = stream.data;
    for packet in data[start..].chunks_mut(188) {
        packet[3] |= 0x80;
    }
    let mut reader = open(data);
    assert!(reader.tracks()[0].is_encrypted());
    assert_eq!(packets(&mut reader), []);
    assert_eq!(reader.duration(), None);
    reader.seek(1_000_000_000).unwrap();
}

#[test]
fn other_files() {
    let open = |data: Vec<u8>| Reader::open(std::io::Cursor::new(data)).unwrap_err();
    assert!(matches!(open(Vec::new()), Error::UnknownFormat));
    assert!(matches!(open(vec![0; 100_000]), Error::UnknownFormat));
    let null = [&[0x47, 0x1f, 0xff, 0x10][..], &[0; 184]].concat();
    assert!(matches!(open(null.repeat(50)), Error::Invalid(_)));
}

/// Interlaced H.264 where each field is a picture of its own.
#[test]
fn fields_of_h264() {
    let mut bits = String::new();
    let number = |value: u32| {
        let code = format!("{:b}", value + 1);
        "0".repeat(code.len() - 1) + &code
    };
    let bytes = |bits: &str| -> Vec<u8> {
        let bits = format!("{bits}1");
        let bits = bits.as_bytes().chunks(8);
        let byte = |part: &[u8]| (0..8).fold(0, |v, i| v << 1 | (part.get(i) == Some(&b'1')) as u8);
        bits.map(byte).collect()
    };
    // Main profile, 720x576 with fields, 4 bits for the number of a frame.
    for value in [0, 0, 2, 1] {
        bits += &number(value);
    }
    bits += "0";
    bits += &(number(44) + &number(17) + "0" + "0" + "1" + "0" + "0");
    let sequence = [&[0, 0, 0, 1, 0x67, 77, 0, 30][..], &bytes(&bits)].concat();
    let picture_set = [
        &[0, 0, 0, 1, 0x68][..],
        &bytes(&(number(0) + &number(0) + "0000")),
    ]
    .concat();
    let field = |start: u8, frame: u32, is_bottom: bool| {
        let bits =
            number(0) + &number(7) + &number(0) + &format!("{frame:04b}1{}", is_bottom as u8);
        [
            &[0, 0, 0, 1, 9, 0xf0, 0, 0, 1, start][..],
            &bytes(&(bits + "1010101010101")),
        ]
        .concat()
    };
    let mut stream = Stream::new(&[(0x1b, AUDIO, &[])]);
    let mut expected = Vec::new();
    for frame in 0..5 {
        let mut first = field(if frame == 0 { 0x65 } else { 0x61 }, frame, false);
        if frame == 0 {
            first.splice(6..6, [sequence.clone(), picture_set.clone()].concat());
        }
        let second = field(0x61, frame, true);
        let time = 90_000 + u64::from(frame) * 3600;
        stream.add(AUDIO, &pes(Some(time), &first));
        stream.add(AUDIO, &pes(Some(time + 1800), &second));
        expected.push([first, second].concat());
    }
    let mut reader = stream.open();
    let info = reader.tracks()[0].video().unwrap();
    assert_eq!((info.width, info.height), (720, 576));
    let found = packets(&mut reader);
    assert_eq!(found.len(), 5);
    for (number, (packet, data)) in (0..).zip(found.iter().zip(&expected)) {
        assert!(packet.data == *data, "{number}");
        assert_eq!(packet.time, Some(number * 40_000_000));
        assert_eq!(packet.is_key, number == 0);
    }
    assert_eq!(reader.duration(), Some(200_000_000));
}
