//! WTV of FFmpeg, and WTV and DVR-MS files made by hand for what it does not write.

mod common;

use std::fs;

use common::{Asf, File, Wtv, WtvTimes, crc32, media_type, mp2, mpeg2, open, packets};
use video_container_tracer::{Codec, Error, Format, Packet, Reader, SubtitlePageKind, TrackKind};

const MS: i64 = 1_000_000;
/// Milliseconds in the units of the files.
const UNITS: i64 = 10_000;
/// The first time in the files made here, in milliseconds.
const START: i64 = 90_000_000;
const CONTINUED: WtvTimes = (-1, -1, 0);

const VIDEO: &str = "73646976-0000-0010-8000-00AA00389B71";
const AUDIO: &str = "73647561-0000-0010-8000-00AA00389B71";
const CAPTION: &str = "B88B8A89-B049-4C80-ADCF-5898985E22C1";
const MPEG_2_VIDEO: &str = "E06D8026-DB46-11CF-B4D1-00805F6CBBEA";
const MPEG_2_AUDIO: &str = "E06D802B-DB46-11CF-B4D1-00805F6CBBEA";
const AC_3: &str = "E06D802C-DB46-11CF-B4D1-00805F6CBBEA";
const WAVE: &str = "05589F81-C356-11CE-BF01-00AA0055595A";
const NONE: &str = "00000000-0000-0000-0000-000000000000";

const VIDEO_AND_SOUND: [u32; 2] = [2, 3];

/// The pictures of a second in decoding order, with when they are shown.
const PICTURES: [(char, i64); 6] = [('I', 2), ('B', 0), ('B', 1), ('P', 5), ('B', 3), ('B', 4)];
const FRAME: i64 = 40;

fn video() -> Vec<u8> {
    media_type(VIDEO, MPEG_2_VIDEO, NONE, &[])
}

fn sound(subtype: &str) -> Vec<u8> {
    let mut wave = vec![0x50, 0, 2, 0, 0x80, 0xbb, 0, 0];
    wave.resize(18, 0);
    media_type(AUDIO, subtype, WAVE, &wave)
}

fn at(milliseconds: i64) -> WtvTimes {
    let start = (START + milliseconds) * UNITS;
    (start, start + 1, 0)
}

/// Pictures and sound for so many times 240 ms, in parts that `add` writes. Pictures
/// come in several parts, and the parts of the sound start inside of its frames.
fn contents(count: i64, mut add: impl FnMut(u32, WtvTimes, &[u8])) {
    let mut rest = Vec::new();
    for group in 0..count {
        let start = group * 6 * FRAME;
        for (index, (kind, shown)) in PICTURES.into_iter().enumerate() {
            let size = if kind == 'I' { 900 } else { 200 };
            let picture = mpeg2(kind, shown as u16, size + index);
            let mut time = at(start + shown * FRAME);
            // The file has no time for some of them.
            if index == 4 {
                time = CONTINUED;
            }
            for part in picture.chunks(500) {
                add(2, time, part);
                time = CONTINUED;
            }
        }
        // 10 frames of 24 ms.
        let frames: Vec<u8> = (0..10).flat_map(|n| mp2((group * 10 + n) as u8)).collect();
        let last = mp2(0).len() / 2;
        let data = [&rest[..], &frames[..frames.len() - last]].concat();
        rest = frames[frames.len() - last..].to_vec();
        // The time is that of the first frame that starts in it.
        add(3, at(start), &data);
    }
}

fn wtv(count: i64) -> Wtv {
    let mut wtv = Wtv::default();
    wtv.stream(2, &video());
    wtv.stream(3, &sound(MPEG_2_AUDIO));
    contents(count, |stream, time, data| wtv.add(stream, time, data));
    wtv
}

fn dvr_ms(count: i64) -> Asf {
    let mut asf = Asf::default();
    asf.video(2, b"DVR ", &[]);
    asf.binary(3, &sound(MPEG_2_AUDIO));
    asf.has_recorded_times(2);
    asf.has_recorded_times(3);
    let mut number = 0;
    contents(count, |stream, time, data| {
        asf.record(stream as u8, number, time, data);
        number = number.wrapping_add(1);
    });
    asf
}

fn of_track(packets: &[Packet], track: usize) -> Vec<&Packet> {
    let packets = packets.iter().filter(|packet| packet.track == track);
    packets.collect()
}

fn check_contents(reader: &mut File, count: i64) -> Vec<Packet> {
    let codecs: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    assert_eq!(codecs, [Codec::Mpeg2Video, Codec::Mp3]);
    let ids: Vec<_> = reader.tracks().iter().map(|track| track.id()).collect();
    assert_eq!(ids, VIDEO_AND_SOUND);
    let info = reader.tracks()[0].video().unwrap();
    assert_eq!((info.width, info.height), (720, 576));
    let all = packets(reader);
    let video = of_track(&all, 0);
    assert_eq!(video.len() as i64, count * 6);
    for (index, packet) in video.into_iter().enumerate() {
        let (group, index) = (index / 6, index % 6);
        let (kind, shown) = PICTURES[index];
        let expected = (group as i64 * 6 + shown) * FRAME * MS;
        assert_eq!(packet.time, Some(expected), "{group} {index}");
        assert_eq!(packet.decode_time, None);
        assert_eq!(packet.is_key, kind == 'I');
        assert_eq!(
            packet.data.len(),
            mpeg2(kind, 0, 0).len() + index + if kind == 'I' { 900 } else { 200 }
        );
        assert!(!packet.is_damaged);
    }
    let sound = of_track(&all, 1);
    // The last one is not whole.
    assert_eq!(sound.len() as i64, count * 10 - 1);
    for (index, packet) in sound.into_iter().enumerate() {
        assert_eq!(packet.data, mp2(index as u8));
        assert_eq!(packet.duration, Some(24 * MS));
        assert_eq!(packet.time, Some(index as i64 * 24 * MS), "{index}");
    }
    let duration = reader.duration().unwrap() / MS;
    assert_eq!(duration, count * 240);
    all
}

/// Seeks to many times, and compares with all packets.
fn check_seeking(reader: &mut File, all: &[Packet]) {
    for tracks in [&[0, 1][..], &[1]] {
        reader.select(tracks);
        let lead = tracks[0];
        for time in (-1..100).map(|time| time * 97 * MS) {
            reader.seek(time).unwrap();
            let rest = packets(reader);
            let first = of_track(&rest, lead)[0];
            let keys = of_track(all, lead).into_iter().filter(|p| p.is_key);
            let mut before = keys.clone().filter(|key| key.time.unwrap() <= time);
            let best = before.next_back().or(keys.clone().next()).unwrap();
            if lead == 0 {
                assert_eq!(first, best, "{time}");
            } else {
                // Sound goes on where the file tells a time.
                let distance = time.clamp(0, 7200 * MS) - first.time.unwrap();
                assert!(distance < 300 * MS, "{time}: {:?}", first.time);
                assert!(distance >= 0 || first.time == Some(0));
            }
            for &track in tracks {
                assert!(of_track(all, track).ends_with(&of_track(&rest, track)));
            }
        }
    }
}

#[test]
fn clip() {
    let data = fs::read("tests/data/clip.wtv").unwrap();
    assert_eq!(Format::detect(&data[..2048]), Some(Format::Wtv));
    let mut reader = open(data);
    assert_eq!(reader.format(), Format::Wtv);
    let codecs: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    assert_eq!(codecs, [Codec::Mpeg2Video, Codec::Mp3]);
    let info = reader.tracks()[0].video().unwrap();
    assert_eq!((info.width, info.height), (64, 48));
    let info = reader.tracks()[1].audio().unwrap();
    assert_eq!((info.sample_rate, info.channels), (48000, 1));
    let list = fs::read_to_string("tests/data/clip.wtv.packets").unwrap();
    let all = packets(&mut reader);
    assert_eq!(all.len(), list.lines().count());
    let lines: Vec<Vec<&str>> = list.lines().map(|line| line.split(' ').collect()).collect();
    // In units of 100 nanoseconds. FFmpeg does not count from the first one.
    let times = lines.iter().map(|line| line[1].parse::<i64>().unwrap());
    let start = times.min().unwrap();
    for track in 0..2 {
        let theirs = lines.iter().filter(|line| line[0] == track.to_string());
        for (packet, line) in of_track(&all, track).iter().zip(theirs) {
            let time = line[1].parse::<i64>().unwrap() - start;
            assert_eq!(packet.time, Some(time * 100), "{line:?}");
            assert_eq!(packet.data.len().to_string(), line[3], "{line:?}");
            assert_eq!(packet.is_key, line[4].starts_with('K'), "{line:?}");
            assert_eq!(format!("{:08x}", crc32(&packet.data)), line[5], "{line:?}");
        }
    }
}

#[test]
fn wtv_video_and_sound() {
    for is_large in [false, true] {
        let mut wtv = wtv(30);
        wtv.is_large = is_large;
        let data = wtv.write();
        let mut reader = open(data.clone());
        assert_eq!(reader.format(), Format::Wtv);
        let all = check_contents(&mut reader, 30);
        check_seeking(&mut reader, &all);
        // The place in the file is that of the times before the contents.
        for packet in &all {
            let offset = packet.offset as usize;
            assert_eq!(data[offset..][..4], [0x5b, 0x05, 0xe6, 0x1b]);
        }
    }
}

#[test]
fn dvr_ms_video_and_sound() {
    let data = dvr_ms(30).write(0);
    assert_eq!(Format::detect(&data), Some(Format::DvrMs));
    let mut reader = open(data);
    assert_eq!(reader.format(), Format::DvrMs);
    assert_eq!(reader.tracks()[0].fourcc(), Some(*b"DVR "));
    let all = check_contents(&mut reader, 30);
    check_seeking(&mut reader, &all);
}

/// The type of the sound is often that of another channel.
#[test]
fn wrong_types() {
    let mut wtv = Wtv::default();
    wtv.stream(2, &video());
    wtv.stream(3, &sound(AC_3));
    contents(80, |stream, time, data| wtv.add(stream, time, data));
    check_contents(&mut open(wtv.write()), 80);
}

/// DVB subtitles come in parts, teletext as pages, and captions as pairs of bytes or as
/// packets of `DTVCC`.
#[test]
fn subtitles() {
    let pes = "E06D8020-DB46-11CF-B4D1-00805F6CBBEA";
    let dvb = "34FFCBC3-D5B3-4171-9002-D4C60301697F";
    let teletext = "F72A76E3-EB0A-11D0-ACE4-0000C0CC16BA";
    let captions = "F52ADDAA-36F0-43F5-95EA-6D866484262A";
    let mut wtv = wtv(2);
    wtv.stream(4, &media_type(pes, dvb, NONE, &[]));
    wtv.stream(5, &media_type(CAPTION, teletext, NONE, &[]));
    wtv.stream(6, &media_type(CAPTION, captions, NONE, &[]));
    let kind = "5DCEC048-D0B9-4163-872C-4F32223BE88A";
    let page = [&[0x59, 8], &b"por"[..], &[0x20, 0, 1, 0, 2]].concat();
    wtv.detail(kind, 4, 8, &page);
    let kind = "9599D950-5F33-4617-AF7C-1E54B510DAA3";
    let page = [&[0x56, 5], &b"fre"[..], &[0x10, 0x88]].concat();
    wtv.detail(kind, 5, 8, &page);

    // A segment with 6 bytes, of which one looks like the end.
    let subtitle = [0x20, 0, 0x0f, 0x10, 0, 1, 0, 6, 1, 0xff, 3, 4, 5, 6, 0xff];
    wtv.add(4, at(100), &subtitle[..10]);
    wtv.add(3, CONTINUED, &[0; 8]);
    wtv.add(4, CONTINUED, &subtitle[10..]);
    wtv.add(4, at(200), &subtitle);
    // The end is missing.
    wtv.add(4, at(300), &subtitle[..12]);
    wtv.add(4, at(400), &subtitle);
    let mut page = vec![0; 3124];
    page[..10].copy_from_slice(&[0x15, 0x15, 0xd0, 0xd0, 0x15, 0xd0, 0x15, 0xd0, 0x15, 0x15]);
    wtv.add(5, at(150), &page);
    let (start, ..) = at(170);
    wtv.add(6, (start, start + 166_667, 0x80), &[0x80, 0x80]);
    wtv.add(6, (start, start + 166_667, 0x100), &[2, 0x21, 0x41]);
    let mut reader = open(wtv.write());
    let all = packets(&mut reader);
    let tracks = &reader.tracks()[2..];
    let codecs: Vec<_> = tracks
        .iter()
        .map(|track| (track.id(), track.codec()))
        .collect();
    let expected = [
        (4, Codec::DvbSubtitle),
        (5, Codec::Teletext),
        (6, Codec::Cea608),
        (6, Codec::Cea708),
    ];
    assert_eq!(codecs, expected);
    assert!(
        tracks
            .iter()
            .all(|track| track.kind() == TrackKind::Subtitle)
    );
    assert_eq!(tracks[0].language(), Some("por"));
    let page = &tracks[0].subtitle_pages()[0];
    assert_eq!((page.number, page.ancillary), (1, Some(2)));
    assert_eq!(page.kind, SubtitlePageKind::HearingImpaired);
    let page = &tracks[1].subtitle_pages()[0];
    assert_eq!((page.number, page.kind), (888, SubtitlePageKind::Normal));
    assert_eq!(page.language.as_deref(), Some("fre"));

    let found: Vec<_> = of_track(&all, 2)
        .into_iter()
        .map(|p| (p.time.unwrap() / MS, &p.data[..], p.is_damaged))
        .collect();
    let expected = [
        (100, &subtitle[..], false),
        (200, &subtitle, false),
        (300, &subtitle[..12], true),
        (400, &subtitle, false),
    ];
    assert_eq!(found, expected);
    let [page] = of_track(&all, 3)[..] else {
        panic!("wrong number of pages");
    };
    assert_eq!(page.time, Some(150 * MS));
    assert_eq!(page.data.len(), 47);
    assert_eq!(page.data[..8], [0x10, 3, 44, 0xe0, 0xe4, 0xa8, 0xa8, 0x0b]);
    for (track, data) in [(4, &[0x80, 0x80][..]), (5, &[2, 0x21, 0x41])] {
        let [caption] = of_track(&all, track)[..] else {
            panic!("wrong number of captions");
        };
        assert_eq!(caption.data, data);
        assert_eq!(caption.time, Some(170 * MS));
        assert_eq!(caption.duration, Some(16_666_700));
    }
}

#[test]
fn details() {
    let mut wtv = Wtv::default();
    let language = "E292666D-9C02-448D-AA8D-781A93FDC395";
    let purpose = "501CBFBE-B849-42CE-9BE9-3DB869FB82B3";
    let descriptor = "107BD41C-A6DA-4691-8369-11B2CDAA288E";
    // This can come before the stream too.
    wtv.detail(language, 3, 12, b"por\0");
    wtv.stream(3, &sound(MPEG_2_AUDIO));
    for stream in 4..7 {
        wtv.stream(stream, &sound(MPEG_2_AUDIO));
    }
    wtv.detail(language, 4, 12, b"nar\0");
    wtv.detail(purpose, 5, 8, &[2, 0, 0, 0]);
    wtv.detail(descriptor, 6, 8, b"\x0a\x04fre\x03");
    for stream in 3..7 {
        wtv.add(stream, at(0), &[mp2(1), mp2(2)].concat());
    }
    let reader = open(wtv.write());
    let found: Vec<_> = reader
        .tracks()
        .iter()
        .map(|track| {
            let is_for = (
                track.is_for_hearing_impaired(),
                track.is_for_visual_impaired(),
            );
            (track.language(), is_for)
        })
        .collect();
    let expected = [
        (Some("por"), (false, false)),
        (None, (false, true)),
        (None, (true, false)),
        (Some("fre"), (false, true)),
    ];
    assert_eq!(found, expected);
    assert_eq!(reader.tracks()[3].descriptors()[0].tag, 10);
    assert_eq!(reader.tracks()[0].format_tag(), Some(0x50));
}

#[test]
fn protected_recordings() {
    let name = "WM/WMRVContentProtected";
    let encrypt = |data: &[u8]| -> Vec<u8> {
        let mut state = 7u32;
        let mut next = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        };
        data.iter().map(|byte| byte ^ next()).collect()
    };
    let is_encrypted = |reader: &File| -> Vec<_> {
        let tracks = reader.tracks().iter();
        tracks.map(|track| track.is_encrypted()).collect()
    };
    let mut protected = Wtv::default();
    protected.stream(2, &video());
    protected.stream(3, &sound(MPEG_2_AUDIO));
    contents(20, |stream, time, data| {
        protected.add(stream, time, &encrypt(data));
    });
    protected.attribute("Title", 1, &common::utf16("Whiplash"));
    protected.attribute(name, 3, &[1, 0, 0, 0]);
    let mut reader = open(protected.write());
    assert_eq!(is_encrypted(&reader), [true, true]);
    assert_eq!(packets(&mut reader), []);
    let duration = reader.duration().unwrap() / MS;
    assert!((4600..4800).contains(&duration), "{duration}");
    reader.seek(1000 * MS).unwrap();
    assert_eq!(packets(&mut reader), []);

    // Some recordings only say that they are.
    for (kind, value) in [(3, vec![1, 0, 0, 0]), (1, common::utf16("false"))] {
        let mut readable = wtv(20);
        readable.attribute(name, kind, &value);
        let mut reader = open(readable.write());
        assert_eq!(is_encrypted(&reader), [false, false]);
        check_contents(&mut reader, 20);
    }

    // Single streams.
    let mut half = Wtv::default();
    half.stream(2, &video());
    half.stream(3, &sound(MPEG_2_AUDIO));
    half.chunk(Wtv::PROTECTION, 2, &[0; 40]);
    contents(20, |stream, time, data| half.add(stream, time, data));
    let mut reader = open(half.write());
    assert_eq!(is_encrypted(&reader), [true, false]);
    assert_eq!(packets(&mut reader).len(), 199);

    // The same in DVR-MS.
    let mut asf = Asf::default();
    asf.video(2, b"DVR ", &[]);
    asf.has_recorded_times(2);
    contents(20, |stream, time, data| {
        if stream == 2 {
            asf.record(2, 0, time, &encrypt(data));
        }
    });
    let name = common::utf16(name);
    let mut attributes = vec![1, 0];
    attributes.extend((name.len() as u16).to_le_bytes());
    attributes.extend(name);
    attributes.extend([3, 0, 4, 0, 1, 0, 0, 0]);
    let kind = "D2D0A440-E307-11D2-97F0-00A0C95EA850";
    asf.header.extend(common::asf_object(kind, &attributes));
    let mut reader = open(asf.write(0));
    assert_eq!(is_encrypted(&reader), [true]);
    assert_eq!(packets(&mut reader), []);
}

/// The sound changes in the middle, and becomes another track.
#[test]
fn changes() {
    let mut wtv = wtv(10);
    let mut samples = vec![1, 0, 1, 0, 0x40, 0x1f, 0, 0, 0x80, 0x3e, 0, 0, 2, 0, 16, 0];
    samples.extend([0, 0]);
    let pcm = "00000001-0000-0010-8000-00AA00389B71";
    wtv.stream(3, &media_type(AUDIO, pcm, WAVE, &samples));
    for number in 0..100 {
        let (start, ..) = at(2400 + number * 40);
        wtv.add(3, (start, start + 40 * UNITS, 0), &[number as u8; 640]);
    }
    let mut reader = open(wtv.write());
    // The end was read for the duration.
    let codecs =
        |reader: &File| -> Vec<_> { reader.tracks().iter().map(|track| track.codec()).collect() };
    assert_eq!(reader.duration(), Some(6400 * MS));
    let all = packets(&mut reader);
    assert_eq!(codecs(&reader), [Codec::Mpeg2Video, Codec::Mp3, Codec::Pcm]);
    assert_eq!(of_track(&all, 1).len(), 99);
    assert_eq!(of_track(&all, 2).len(), 100);
    assert_eq!(of_track(&all, 2)[7].time, Some(2680 * MS));
    assert_eq!(of_track(&all, 2)[7].duration, Some(40 * MS));
    // Before and after the change.
    reader.select(&[1, 2]);
    reader.seek(500 * MS).unwrap();
    let rest = packets(&mut reader);
    assert!(of_track(&all, 1).ends_with(&of_track(&rest, 1)));
    assert_eq!(of_track(&all, 2), of_track(&rest, 2));
    reader.select(&[2]);
    reader.seek(5000 * MS).unwrap();
    assert_eq!(reader.next_packet().unwrap().unwrap().data, [65; 640]);
    assert_eq!(codecs(&reader).len(), 3);
}

#[test]
fn damaged_files() {
    // A part of the timeline is overwritten, in the middle of a chunk.
    let mut broken = wtv(30);
    let middle = broken.timeline.len() / 2;
    broken.timeline[middle..middle + 3000].fill(0x33);
    let mut reader = open(broken.write());
    let all = packets(&mut reader);
    let whole = of_track(&all, 0).iter().filter(|p| !p.is_damaged).count();
    assert!((165..180).contains(&whole), "{whole}");
    assert!(all.iter().any(|packet| packet.is_damaged));
    let last = of_track(&all, 0).last().unwrap().time;
    assert_eq!(last, Some((29 * 6 + 4) * FRAME * MS));

    // The end is missing. The sectors are from the last to the first, so use DVR-MS
    // for that.
    let data = dvr_ms(30).write(0);
    let mut reader = open(data[..data.len() / 2].to_vec());
    let all = packets(&mut reader);
    assert!((80..100).contains(&of_track(&all, 0).len()));
    let duration = reader.duration().unwrap() / MS;
    assert!((3400..3800).contains(&duration), "{duration}");

    // A data packet is missing.
    let mut asf = dvr_ms(30);
    let at = asf.data.len() / 2 / Asf::PACKET * Asf::PACKET;
    asf.data.drain(at..at + Asf::PACKET);
    let all = packets(&mut open(asf.write(0)));
    assert!(all.len() >= 180 + 299 - 14);

    let data = wtv(1).write();
    for size in [16, 60, 4096, 5000] {
        let result = Reader::open(std::io::Cursor::new(data[..size].to_vec()));
        assert!(matches!(result, Err(Error::Invalid(_))), "{size}");
    }
}
