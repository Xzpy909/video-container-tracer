//! NUT files of FFmpeg, and files made by hand for what it does not write.

mod common;

use std::fs;
use std::io::Cursor;

use common::{File, NUT_INDEX, NUT_INFO, NUT_STREAM, Nut, crc32, open, packets};
use video_container_tracer::{Codec, Error, Format, Packet, PcmFormat, Reader, TrackKind};

const MS: i64 = 1_000_000;
const KEY: u64 = Nut::KEY;

#[test]
fn clip() {
    let data = fs::read("tests/data/clip.nut").unwrap();
    assert_eq!(Format::detect(&data[..2048]), Some(Format::Nut));
    let mut reader = open(data);
    let [video, sound] = reader.tracks() else {
        panic!("wrong number of tracks");
    };
    assert_eq!((video.codec(), video.id()), (Codec::Mpeg4Video, 0));
    assert_eq!(video.fourcc(), Some(*b"FMP4"));
    assert!(video.config().unwrap().starts_with(&[0, 0, 1, 0xb0]));
    let info = video.video().unwrap();
    assert_eq!((info.width, info.height), (64, 48));
    assert_eq!(info.pixel_aspect, Some((1, 1)));
    assert_eq!(
        (sound.codec(), sound.format_tag()),
        (Codec::Mp3, Some(0x55))
    );
    assert_eq!(sound.language(), Some("fre"));
    assert_eq!(sound.name(), Some("Moonforge"));
    let info = sound.audio().unwrap();
    assert_eq!((info.sample_rate, info.channels), (48000, 1));
    let duration = reader.duration().unwrap() / MS;
    assert!((2000..2060).contains(&duration), "{duration}");

    let all = packets(&mut reader);
    let list = fs::read_to_string("tests/data/clip.nut.packets").unwrap();
    assert_eq!(all.len(), list.lines().count());
    for (track, rate) in [(0, 51200), (1, 48000)] {
        let ours = all.iter().filter(|packet| packet.track == track);
        let start = format!("{track} ");
        let theirs = list.lines().filter(|line| line.starts_with(&start));
        for (packet, line) in ours.zip(theirs) {
            let fields: Vec<&str> = line.split(' ').collect();
            let time = i128::from(packet.time.unwrap()) * rate;
            let expected = fields[1].parse::<i128>().unwrap() * 1_000_000_000;
            // The first sound counts as 0.
            let expected = expected - 815 * 1_000_000_000 * rate / 48000;
            assert!((time - expected).abs() <= rate, "{line}");
            assert_eq!(packet.data.len().to_string(), fields[3], "{line}");
            assert_eq!(packet.is_key, fields[4].starts_with('K'), "{line}");
            assert_eq!(format!("{:08x}", crc32(&packet.data)), fields[5], "{line}");
            assert!(!packet.is_damaged);
        }
    }
    check_seeking(&mut reader, &all);
}

/// Seeks to many times with each track, and compares with all packets.
fn check_seeking(reader: &mut File, all: &[Packet]) {
    let count = reader.tracks().len();
    for lead in 0..count {
        let is_video = reader.tracks()[lead].kind() == TrackKind::Video;
        let selected: Vec<usize> = match is_video {
            true => (0..count).collect(),
            false => vec![lead],
        };
        reader.select(&selected);
        for time in (-100..9000).step_by(37).map(|time| time * MS) {
            reader.seek(time).unwrap();
            let rest = packets(reader);
            let mut keys = all.iter().filter(|p| p.track == lead && p.is_key);
            let first = keys.clone().next().unwrap();
            let best = keys.rfind(|key| key.time.unwrap() <= time);
            let best = best.unwrap_or(first);
            let found = rest.iter().find(|p| p.track == lead).unwrap();
            assert!(found == best, "{lead} {time}");
            for &track in &selected {
                let of_track = |p: &&Packet| p.track == track;
                let rest: Vec<_> = rest.iter().filter(of_track).collect();
                let all: Vec<_> = all.iter().filter(of_track).collect();
                assert!(all.ends_with(&rest), "{lead} {track} {time}");
                // Sound is there from the time of the picture on, if there is any.
                let is_sound = reader.tracks()[track].kind() == TrackKind::Audio;
                if is_sound && all[0].time <= best.time {
                    assert!(rest[0].time <= best.time, "{track} {time}");
                }
            }
        }
    }
    reader.select(&(0..count).collect::<Vec<_>>());
}

/// 8 seconds with B-frames and sound, with a syncpoint every 500 ms.
fn movie(flags: Option<u64>) -> Nut {
    let mut nut = Nut::new(2, flags);
    nut.stream(0, 0, b"XVID", &[], [64, 48]);
    nut.stream(1, 1, b"PSD\x10", &[], [8000, 1]);
    let has_syncs = flags.is_none_or(|flags| flags & 2 == 0);
    if !has_syncs {
        nut.sync(0);
    }
    for number in 0..81u64 {
        let time = 1000 + number * 100;
        if has_syncs && number % 5 == 0 {
            nut.sync(time);
        }
        // A picture that is shown after the next two.
        let shown = match number % 3 {
            0 => time + 200,
            _ => time - 100,
        };
        let is_key = number % 12 == 0;
        let picture = [&[0, 0, 1, 0xb6][..], &[number as u8; 60]].concat();
        nut.frame(
            0,
            shown + 100,
            (u64::from(is_key) * KEY) | Nut::ELIDED,
            &picture,
        );
        nut.frame(1, time * 8, KEY, &[number as u8; 1600]);
    }
    nut
}

#[test]
fn b_frames_and_seeking() {
    for flags in [None, Some(0), Some(2)] {
        let mut reader = open(movie(flags).data);
        assert_eq!(reader.duration(), Some(8200 * MS));
        let all = packets(&mut reader);
        assert_eq!(all.len(), 162);
        assert!(all.iter().all(|packet| !packet.is_damaged));
        let times: Vec<_> = all.iter().filter(|packet| packet.track == 0).collect();
        let times = times.iter().map(|packet| packet.time.unwrap() / MS);
        // The first sound is at 1000 ms.
        assert_eq!(times.take(4).collect::<Vec<_>>(), [300, 100, 200, 600]);
        assert_eq!(all[0].data[..5], [0, 0, 1, 0xb6, 0]);
        assert_eq!(all[1].duration, Some(100 * MS));
        check_seeking(&mut reader, &all);
    }
}

/// Times have only their lower bits if they are close to the last one.
#[test]
fn short_times() {
    let mut nut = Nut::new(1, None);
    nut.stream(0, 0, b"MJPG", &[], [64, 48]);
    nut.sync(1000);
    for time in [1000, 1064, 1010, 1070, 1130] {
        nut.coded_frame(0, time % (1 << Nut::BITS), KEY, &[5; 9]);
    }
    let all = packets(&mut open(nut.data));
    let times: Vec<_> = all.iter().map(|packet| packet.time.unwrap() / MS).collect();
    assert_eq!(times, [0, 64, 10, 70, 130]);
}

#[test]
fn subtitles_and_other_tracks() {
    let mut nut = Nut::new(5, None);
    nut.stream(0, 2, b"SSA\0", b"[Script Info]", [0; 2]);
    nut.stream(1, 2, b"UTF8", &[], [0; 2]);
    nut.stream(2, 2, b"DVBS", &[0, 1, 0, 2], [0; 2]);
    nut.stream(3, 3, b"UTF8", &[], [0; 2]);
    // A stream without a header.
    nut.info(1, &[("X-Language", "pt"), ("Title", "Calypso")]);
    nut.info(2, &[("language", "ger")]);
    nut.sync(0);
    nut.frame(0, 0, KEY, b"0,0,Default,,0,0,0,,Whiplash");
    nut.frame(1, 500, KEY, b"Moonforge");
    nut.frame(2, 600, KEY, &[0x0f, 0x80, 0, 1, 0, 0]);
    nut.frame(3, 700, KEY, b"Calypso");
    nut.frame(4, 800, KEY, b"?");
    // The end of a text.
    nut.frame(1, 900, KEY | 2, b"");
    let mut reader = open(nut.data);
    let tracks: Vec<_> = reader
        .tracks()
        .iter()
        .map(|t| (t.codec(), t.kind()))
        .collect();
    let expected = [
        (Codec::Ssa, TrackKind::Subtitle),
        (Codec::Text, TrackKind::Subtitle),
        (Codec::DvbSubtitle, TrackKind::Subtitle),
        (Codec::Other, TrackKind::Other),
        (Codec::Other, TrackKind::Other),
    ];
    assert_eq!(tracks, expected);
    assert_eq!(reader.tracks()[0].config(), Some(&b"[Script Info]"[..]));
    assert_eq!(reader.tracks()[1].language(), Some("por"));
    assert_eq!(reader.tracks()[1].name(), Some("Calypso"));
    let page = &reader.tracks()[2].subtitle_pages()[0];
    assert_eq!((page.number, page.ancillary), (1, Some(2)));
    assert_eq!(page.language.as_deref(), Some("ger"));
    let all = packets(&mut reader);
    let sizes: Vec<_> = all.iter().map(|packet| packet.data.len()).collect();
    assert_eq!(sizes, [28, 9, 9, 7]);
    // As in a broadcast.
    assert_eq!(all[2].data, [0x20, 0, 0x0f, 0x80, 0, 1, 0, 0, 0xff]);
}

#[test]
fn h264_as_in_mp4() {
    let config = [
        1, 66, 0, 10, 0xff, 0xe1, 0, 4, 0x67, 66, 0, 10, 1, 0, 1, 0x68,
    ];
    let mut nut = Nut::new(1, None);
    nut.stream(0, 0, b"H264", &config, [64, 48]);
    nut.sync(0);
    nut.frame(0, 0, KEY, &[0, 0, 0, 2, 0x65, 9, 0, 0, 0, 1, 6]);
    let mut reader = open(nut.data);
    let expected = [0, 0, 0, 1, 0x67, 66, 0, 10, 0, 0, 0, 1, 0x68];
    assert_eq!(reader.tracks()[0].config(), Some(&expected[..]));
    let data = &packets(&mut reader)[0].data;
    assert_eq!(data[..], [0, 0, 0, 1, 0x65, 9, 0, 0, 0, 1, 6]);
}

#[test]
fn details_of_tracks() {
    // As MPlayer writes it.
    let mut bitmap = vec![0; 42];
    bitmap[0] = 40;
    bitmap[16..20].copy_from_slice(b"XVID");
    bitmap[40..].fill(7);
    let mut nut = Nut::new(2, None);
    nut.stream(0, 0, b"XVID", &bitmap, [64, 48]);
    nut.stream(1, 1, &[24, b'D', b'S', b'P'], &[], [48000, 2]);
    let reader = open(nut.data);
    let [video, sound] = reader.tracks() else {
        panic!("wrong number of tracks");
    };
    assert_eq!(video.config(), Some(&[7, 7][..]));
    assert_eq!(video.windows_format(), Some(&bitmap[..]));
    assert_eq!(video.video().unwrap().pixel_aspect, Some((4, 3)));
    let pcm = PcmFormat {
        bits: 24,
        is_float: false,
        is_signed: true,
        is_big_endian: true,
    };
    assert_eq!(sound.audio().unwrap().pcm, Some(pcm));
}

/// Version 4 can have something next to frames.
#[test]
fn side_data() {
    let mut nut = Nut::new(1, Some(1));
    nut.stream(0, 1, b"Opus", b"OpusHead", [48000, 2]);
    nut.sync(0);
    let mut data = vec![3];
    data.extend([Nut::sized(b"SkipStart"), Nut::signed(312)].concat());
    data.extend([Nut::sized(b"SkipEnd"), Nut::signed(48)].concat());
    let palette = [Nut::sized(b"bin"), Nut::sized(&[1, 2, 3])].concat();
    data.extend([Nut::sized(b"Palette"), Nut::signed(-2), palette].concat());
    data.push(1);
    data.extend(Nut::named("Title", "Whiplash"));
    data.extend([0xfc, 1, 2]);
    nut.frame(0, 0, KEY | Nut::SIDE_DATA, &data);
    let packet = &packets(&mut open(nut.data))[0];
    assert_eq!(packet.data, [0xfc, 1, 2]);
    assert_eq!((packet.trim_start, packet.trim_end), (6_500_000, MS));
}

#[test]
fn damage() {
    let good = movie(None).data;
    let all = packets(&mut open(good.clone()));
    // Another size for the frame at 3 seconds. It then ends in the middle of the next.
    let at = all[60].offset as usize;
    let mut data = good.clone();
    assert_eq!(data[at + 6], 64);
    data[at + 6] = 70;
    let found = packets(&mut open(data));
    // It goes on at the next syncpoint.
    assert_eq!(found[..60], all[..60]);
    assert!(found[60].is_damaged);
    assert!(found[61..] == all[70..]);

    // A syncpoint is damaged.
    let start = [&common::NUT_SYNC[..], &[7]].concat();
    let places = good.windows(9).enumerate();
    let places = places.filter(|(_, bytes)| *bytes == start);
    let third = places.map(|(at, _)| at).nth(2).unwrap();
    let mut data = good.clone();
    data[third + 3] ^= 1;
    let found = packets(&mut open(data));
    assert!(found.len() == 152 && found[19].is_damaged);
    assert!(found[20..] == all[30..]);

    // The end is missing.
    let end = all[101].offset as usize + 500;
    let mut reader = open(good[..end].to_vec());
    let found = packets(&mut reader);
    assert_eq!(found.len(), 102);
    assert!(found[101].is_damaged && !found[100].is_damaged);
    assert!((5000..5300).contains(&(reader.duration().unwrap() / MS)));

    // The start is missing. The headers come again later.
    let start = 25;
    let first = all[0].offset as usize;
    let sync = first - 16;
    let data = [&good[sync..all[40].offset as usize - 16], &good[start..]].concat();
    assert_eq!(Format::detect(&data), Some(Format::Nut));
    let found = packets(&mut open(data));
    assert_eq!(found.len(), 162);
}

#[test]
fn frames_with_a_checksum() {
    let mut nut = Nut::new(1, None);
    nut.stream(0, 0, b"MJPG", &[], [64, 48]);
    nut.sync(0);
    nut.frame(0, 0, KEY | Nut::CHECKSUM, &[1; 21_000]);
    // More headers, and an index that is larger than 4096 bytes.
    nut.stream(0, 0, b"MJPG", &[], [64, 48]);
    nut.block(NUT_INFO, &[0; 5000]);
    nut.sync(5000);
    nut.frame(0, 5000, KEY | Nut::CHECKSUM, &[2; 21_000]);
    nut.block(NUT_INDEX, &[0; 5000]);
    let all = packets(&mut open(nut.data.clone()));
    let times: Vec<_> = all.iter().map(|packet| packet.time.unwrap() / MS).collect();
    assert_eq!(times, [0, 5000]);
    assert!(all.iter().all(|packet| !packet.is_damaged));

    // Without a checksum, this is too large.
    let mut nut = Nut::new(1, None);
    nut.stream(0, 0, b"MJPG", &[], [64, 48]);
    nut.sync(0);
    nut.frame(0, 0, KEY, &[1; 21_000]);
    assert_eq!(packets(&mut open(nut.data)).len(), 0);
}

#[test]
fn errors() {
    let error = |data: Vec<u8>| Reader::open(Cursor::new(data)).err().unwrap();
    let nut = Nut::new(1, None);
    assert!(matches!(error(nut.data.clone()), Error::Invalid(_)));
    // The version, and with that the checksum.
    let mut data = nut.data.clone();
    data[34] = 2;
    assert!(matches!(error(data.clone()), Error::Unsupported(_)));
    data[34] = 3;
    data[40] ^= 1;
    assert!(matches!(error(data), Error::Invalid(_)));
    // A stream that the main header does not have.
    let mut nut = nut;
    nut.block(NUT_STREAM, &[1, 0, 4]);
    assert!(matches!(error(nut.data), Error::Invalid(_)));
}
