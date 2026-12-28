//! Ogg files of FFmpeg and ogmtools, and files made by hand for what they do not
//! write.

mod common;

use std::fs;

use common::{Ogg, crc32, mp2, open, packets};
use video_container_tracer::{Codec, Error, Format, Packet, Reader, TrackKind};

const MS: i64 = 1_000_000;
const FIRST: u8 = Ogg::FIRST;
const LAST: u8 = Ogg::LAST;
const REST: u8 = Ogg::REST;

const KEY: u8 = 8;
/// How long the packet lasts has one byte.
const LENGTH_1: u8 = 0x40;
const LENGTH_2: u8 = 0x80;

fn read(name: &str) -> Vec<u8> {
    fs::read(format!("tests/data/{name}")).unwrap()
}

fn times(packets: &[Packet], track: usize) -> Vec<i64> {
    let packets = packets.iter().filter(|packet| packet.track == track);
    packets.map(|packet| packet.time.unwrap() / MS).collect()
}

/// Compares a clip with what ffprobe says. Each track has the number of units in a
/// second.
fn compare(name: &str, tracks: &[(Codec, i64)]) {
    let data = read(name);
    assert_eq!(Format::detect(&data[..2048]), Some(Format::Ogg));
    let mut reader = open(data);
    assert_eq!(reader.format(), Format::Ogg);
    let found: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    let codecs: Vec<_> = tracks.iter().map(|track| track.0).collect();
    assert_eq!(found, codecs);
    let info = reader.tracks()[0].video().unwrap();
    assert_eq!((info.width, info.height), (64, 48));
    let info = reader.tracks()[1].audio().unwrap();
    assert_eq!((info.sample_rate, info.channels), (48000, 1));
    let duration = reader.duration().unwrap() / MS;
    assert!((1990..2100).contains(&duration), "{duration}");

    let list = fs::read_to_string(format!("tests/data/{name}.packets")).unwrap();
    // FFmpeg also has the packets that only remove the text.
    let list: Vec<&str> = list
        .lines()
        .filter(|line| !line.contains(" 1 K__ "))
        .collect();
    let ours = packets(&mut reader);
    assert_eq!(ours.len(), list.len());
    for (track, &(codec, rate)) in tracks.iter().enumerate() {
        let ours = ours.iter().filter(|packet| packet.track == track);
        let start = format!("{track} ");
        let theirs = list.iter().filter(|line| line.starts_with(&start));
        for (number, (packet, line)) in ours.zip(theirs).enumerate() {
            let fields: Vec<&str> = line.split(' ').collect();
            // FFmpeg gives the first packet of Vorbis a length, but it has no sound.
            if codec != Codec::Vorbis || number > 0 {
                let time = i128::from(packet.time.unwrap()) * i128::from(rate);
                let expected = fields[1].parse::<i128>().unwrap() * 1_000_000_000;
                assert!((time - expected).abs() <= i128::from(rate), "{line}");
            }
            // FFmpeg leaves the 0 after the text there.
            let end: &[u8] = if codec == Codec::Text { &[0] } else { &[] };
            let data = [&packet.data, end].concat();
            assert_eq!(data.len().to_string(), fields[3], "{line}");
            assert_eq!(packet.is_key, fields[4].starts_with('K'), "{line}");
            assert_eq!(format!("{:08x}", crc32(&data)), fields[5], "{line}");
            assert!(!packet.is_damaged);
        }
    }
}

#[test]
fn theora_and_vorbis() {
    compare("clip.ogv", &[(Codec::Theora, 25), (Codec::Vorbis, 48000)]);
    let reader = open(read("clip.ogv"));
    // The number of headers but one, and their sizes but the last one.
    let config = reader.tracks()[0].config().unwrap();
    assert_eq!(config[..2], [2, 42]);
    let config = reader.tracks()[1].config().unwrap();
    assert_eq!(config[..2], [2, 30]);
}

#[test]
fn vp8_and_opus() {
    compare("vp8.ogv", &[(Codec::Vp8, 25), (Codec::Opus, 48000)]);
    let mut reader = open(read("vp8.ogv"));
    let config = reader.tracks()[1].config().unwrap();
    assert!(config.starts_with(b"OpusHead"));
    let packets = packets(&mut reader);
    // The first samples are only for the decoder.
    let first = packets.iter().find(|packet| packet.track == 1).unwrap();
    assert!(first.time.unwrap() < 0);
    assert_eq!(first.trim_start, -first.time.unwrap());
}

#[test]
fn ogm() {
    compare(
        "clip.ogm",
        &[
            (Codec::Mpeg4Video, 25),
            (Codec::Mp3, 48000),
            (Codec::Text, 1000),
        ],
    );
    let mut reader = open(read("clip.ogm"));
    let track = &reader.tracks()[0];
    assert_eq!(track.fourcc(), Some(*b"XVID"));
    assert_eq!(track.windows_format().unwrap()[16..20], *b"XVID");
    assert_eq!(reader.tracks()[1].format_tag(), Some(0x55));
    let track = &reader.tracks()[2];
    assert_eq!(track.kind(), TrackKind::Subtitle);
    assert_eq!(track.language(), Some("eng"));
    let packets = packets(&mut reader);
    let text: Vec<_> = packets
        .iter()
        .filter(|packet| packet.track == 2)
        .map(|packet| {
            let text = std::str::from_utf8(&packet.data).unwrap();
            let duration = packet.duration.unwrap() / MS;
            (text.trim_end(), packet.time.unwrap() / MS, duration)
        })
        .collect();
    let second = text[1].0.replace('\r', "");
    assert_eq!(text[0], ("Moonforge", 250, 650));
    assert_eq!(second, "<i>Whiplash</i>\nCalypso");
    assert_eq!((text[1].1, text[1].2), (1200, 550));
}

/// Video with 25 pictures per second.
fn ogm_video(fourcc: &[u8; 4]) -> Vec<u8> {
    Ogg::ogm("video", fourcc, 400_000, 1, &[64, 0, 0, 0, 48, 0, 0, 0])
}

/// Text with times in milliseconds.
fn ogm_text() -> Vec<u8> {
    Ogg::ogm("text", &[0; 4], 10_000, 1, &[0; 8])
}

#[test]
fn text_of_ogm() {
    let mut ogg = Ogg::default();
    ogg.page(1, FIRST, 0, &[&ogm_text()]);
    ogg.comments(1, b"\x03vorbis", &["LANGUAGE=French", "TITLE=Whiplash"]);
    ogg.page(1, 0, 1000, &[b"\x88\xe8\x03Moonforge\0"]);
    // Programs also write what removes the text, which says nothing new.
    ogg.page(1, 0, 2000, &[b"\x48\x01 \0"]);
    // Longer than a minute, with three bytes, and text without its end.
    ogg.page(1, LAST, 70_000, &[b"\xc8\x70\x11\x01Calypso"]);
    let mut reader = open(ogg.data);
    let track = &reader.tracks()[0];
    assert_eq!((track.codec(), track.id()), (Codec::Text, 1));
    assert_eq!(track.language(), Some("fre"));
    assert_eq!(track.name(), Some("Whiplash"));
    let packets = packets(&mut reader);
    let found: Vec<_> = packets
        .iter()
        .map(|packet| {
            let duration = packet.duration.unwrap() / MS;
            (&packet.data[..], packet.time.unwrap() / MS, duration)
        })
        .collect();
    let expected: [(&[u8], i64, i64); 2] =
        [(b"Moonforge", 1000, 1000), (b"Calypso", 70_000, 70_000)];
    assert_eq!(found, expected);
    // Subtitles alone can be found too, also while one is shown.
    reader.seek(1500 * MS).unwrap();
    assert_eq!(reader.next_packet().unwrap().unwrap().data, b"Moonforge");
    reader.seek(2500 * MS).unwrap();
    assert_eq!(reader.next_packet().unwrap().unwrap().data, b"Calypso");
}

#[test]
fn pictures_in_another_order() {
    let mut ogg = Ogg::default();
    ogg.page(1, FIRST, 0, &[&ogm_video(b"DX50")]);
    ogg.comments(1, b"\x03vorbis", &[]);
    for (number, kind) in [0u8, 1, 2, 1, 2, 1].into_iter().enumerate() {
        let flags = if number == 0 { KEY } else { 0 };
        let data = [flags, 0, 0, 1, 0xb6, kind << 6 | 0x10, 0x60, number as u8];
        ogg.page(1, 0, number as i64, &[&data]);
    }
    let packets = packets(&mut open(ogg.data));
    let first = packets[0].time.unwrap() / MS;
    let shown: Vec<_> = times(&packets, 0).iter().map(|time| time - first).collect();
    assert_eq!(shown, [0, 80, 40, 160, 120, 200]);
    assert!(packets[0].is_key && !packets[1].is_key);
}

#[test]
fn video_from_before_0() {
    // Some files were made this way to move the sound against the picture.
    let mut ogg = Ogg::default();
    ogg.page(1, FIRST, 0, &[&ogm_video(b"DX50")]);
    ogg.page(2, FIRST, 0, &[&ogm_text()]);
    ogg.page(2, 0, 0, &[b"\x48\x09Moonforge"]);
    for (number, kind) in [0u8, 1, 2, 1, 2, 1].into_iter().enumerate() {
        let flags = if number == 0 { KEY } else { 0 };
        let data = [flags, 0, 0, 1, 0xb6, kind << 6 | 0x10, 0x60, number as u8];
        ogg.page(1, 0, number as i64 - 25, &[&data]);
    }
    let mut reader = open(ogg.data);
    let all = packets(&mut reader);
    let first = times(&all, 0)[0];
    let shown: Vec<_> = times(&all, 0).iter().map(|time| time - first).collect();
    assert_eq!(shown, [0, 80, 40, 160, 120, 200]);
    // The text is a second after the first picture is decoded.
    assert_eq!(times(&all, 1), [1000]);
    reader.seek(0).unwrap();
    assert_eq!(times(&packets(&mut reader), 0), times(&all, 0));
}

#[test]
fn positions_of_vorbis_that_move() {
    let mut clip = open(read("clip.ogv"));
    let config = clip.tracks()[1].config().unwrap().to_vec();
    assert!(config[2] < 255);
    let second = 3 + usize::from(config[1]);
    let third = second + usize::from(config[2]);
    clip.select(&[1]);
    let sound = packets(&mut clip);
    // One packet in each page, some of which have positions that are 300 samples later.
    let change = |is_changed: fn(usize) -> bool| {
        let mut ogg = Ogg::default();
        ogg.page(1, FIRST, 0, &[&config[3..second]]);
        ogg.page(1, 0, 0, &[&config[second..third], &config[third..]]);
        for (number, packet) in sound.iter().enumerate() {
            let end = packet.time.unwrap() + packet.duration.unwrap();
            let samples = (end * 48 + MS / 2) / MS;
            let late = if is_changed(number) { 300 } else { 0 };
            ogg.page(1, 0, samples + late, &[&packet.data]);
        }
        times(&packets(&mut open(ogg.data)), 0)
    };
    let before = change(|_| false);
    assert_eq!(before, times(&sound, 1));
    // One alone is wrong, but several are right.
    assert_eq!(change(|number| number == 20), before);
    let after = change(|number| number >= 20);
    assert_eq!(after[0], before[0]);
    let last = before.len() - 1;
    assert!((6..=7).contains(&(after[last] - before[last])));
}

#[test]
fn sound_of_ogm() {
    let mut ogg = Ogg::default();
    // MP2 with 24 ms in each frame of 192 bytes, divided anywhere.
    let format = [2, 0, 0, 0, 0, 0x1f, 0, 0];
    let header = Ogg::ogm("audio", b"0050", 10_000_000, 48000, &format);
    ogg.page(7, FIRST, 0, &[&header]);
    ogg.comments(7, b"\x03vorbis", &["LANGUAGE=ger"]);
    let frames: Vec<u8> = (0..20).flat_map(mp2).collect();
    let size = frames.len() / 20;
    for (number, part) in frames.chunks(size * 2).enumerate() {
        let packet = [&[KEY | LENGTH_2, 0, 9][..], part].concat();
        ogg.page(7, 0, number as i64 * 2304, &[&packet]);
    }
    let mut reader = open(ogg.data);
    let track = &reader.tracks()[0];
    assert_eq!(track.codec(), Codec::Mp3);
    assert_eq!(track.language(), Some("ger"));
    let info = track.audio().unwrap();
    assert_eq!((info.sample_rate, info.channels), (48000, 2));
    let packets = packets(&mut reader);
    assert_eq!(packets.len(), 20);
    assert!(packets.iter().all(|packet| packet.data.len() == size));
    let expected: Vec<i64> = (0..20).map(|number| number * 24).collect();
    assert_eq!(times(&packets, 0), expected);
}

#[test]
fn first_version_of_ogm() {
    let header = |kind: u32| {
        let mut out = b"\x01Direct Show Samples embedded in Ogg".to_vec();
        out.resize(200, 0);
        out[96..100].copy_from_slice(&kind.to_le_bytes());
        out
    };
    let mut video = header(0x0558_9f80);
    video[68..72].copy_from_slice(b"DIV3");
    video[164..168].copy_from_slice(&400_000u32.to_le_bytes());
    video[176] = 64;
    video[180] = 48;
    video[186] = 24;
    let mut audio = header(0x0558_9f81);
    audio[124..142].copy_from_slice(&[
        1, 0, 1, 0, 0x40, 0x1f, 0, 0, 0x80, 0x3e, 0, 0, 2, 0, 16, 0, 0, 0,
    ]);
    let mut ogg = Ogg::default();
    ogg.page(1, FIRST, 0, &[&video]);
    ogg.page(2, FIRST, 0, &[&audio]);
    for number in 0..5u8 {
        let flags = if number == 0 { KEY } else { 0 };
        ogg.page(1, 0, number.into(), &[&[flags, number]]);
        let sound = [&[KEY | LENGTH_2, 0x40, 1][..], &[number; 640]].concat();
        ogg.page(2, 0, i64::from(number) * 320, &[&sound]);
    }
    let mut reader = open(ogg.data);
    let codecs: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    assert_eq!(codecs, [Codec::MsMpeg4V3, Codec::Pcm]);
    let info = reader.tracks()[0].video().unwrap();
    assert_eq!((info.width, info.height), (64, 48));
    assert_eq!(reader.duration(), Some(200 * MS));
    let packets = packets(&mut reader);
    for track in 0..2 {
        assert_eq!(times(&packets, track), [0, 40, 80, 120, 160]);
    }
    assert_eq!(packets[1].data, [0; 640]);
}

fn kate_text(start: i64, duration: i64, text: &str) -> Vec<u8> {
    let mut out = vec![0];
    for number in [start, duration, 0] {
        out.extend(number.to_le_bytes());
    }
    out.extend((text.len() as u32).to_le_bytes());
    out.extend(text.as_bytes());
    out
}

#[test]
fn kate() {
    let mut ogg = Ogg::default();
    ogg.page(3, FIRST, 0, &[&Ogg::kate("pt_BR", 3)]);
    ogg.comments(3, b"\x81kate\0\0\0\0", &[]);
    ogg.page(3, 0, 0, &[b"\x82kate\0\0\0\0\0"]);
    ogg.page(3, 0, 1000 << 32, &[&kate_text(1000, 1500, "Moonforge")]);
    // The stream goes on, but there is nothing to show.
    ogg.page(3, 0, 3000 << 32, &[b"\x01"]);
    // Two texts at the same time, in one page.
    let texts = [
        kate_text(5000, 4000, "Whiplash"),
        kate_text(5500, 750, "Calypso"),
    ];
    ogg.page(3, 0, 5500 << 32, &[&texts[0], &texts[1]]);
    ogg.page(3, LAST, 9000 << 32, &[b"\x7f"]);
    let mut reader = open(ogg.data);
    let track = &reader.tracks()[0];
    assert_eq!(
        (track.codec(), track.kind()),
        (Codec::Kate, TrackKind::Subtitle)
    );
    assert_eq!(track.language(), Some("por"));
    // The headers as in Matroska.
    assert_eq!(track.config().unwrap()[..2], [2, 64]);
    let packets = packets(&mut reader);
    assert_eq!(times(&packets, 0), [1000, 5000, 5500]);
    let durations = packets.iter().map(|packet| packet.duration.unwrap() / MS);
    assert!(durations.eq([1500, 4000, 750]));
    assert_eq!(packets[1].data, texts[0]);
}

/// Theora with a key every 10 pictures and one page for each. Text belongs to it.
fn theora(ogg: &mut Ogg, serial: u32, count: i64) {
    ogg.page(serial, FIRST, 0, &[&Ogg::theora()]);
    ogg.comments(serial, b"\x81theora", &["TITLE=Moonforge"]);
    ogg.page(serial, 0, 0, &[b"\x82theora"]);
    for number in 0..count {
        theora_picture(ogg, serial, number);
    }
}

fn theora_picture(ogg: &mut Ogg, serial: u32, number: i64) {
    let after = number % 10;
    let kind = if after == 0 { 0 } else { 0x40 };
    let position = (number - after + 1) << 6 | after;
    ogg.page(serial, 0, position, &[&[kind, number as u8, 1, 2, 3]]);
}

#[test]
fn skeleton() {
    let mut ogg = Ogg::default();
    ogg.page(9, FIRST, 0, &[&[&b"fishead\0"[..], &[0; 56]].concat()]);
    ogg.page(1, FIRST, 0, &[&Ogg::theora()]);
    ogg.page(2, FIRST, 0, &[&Ogg::kate("", 1)]);
    let mut about = b"fisbone\0\x2c\0\0\0\x02\0\0\0".to_vec();
    about.resize(52, 0);
    about.extend(b"Language: de\r\nRole: text/captions\r\nTitle: Calypso\r\n");
    ogg.page(9, 0, 0, &[&about]);
    ogg.comments(1, b"\x81theora", &[]);
    ogg.page(1, 0, 0, &[b"\x82theora"]);
    ogg.page(9, LAST, 0, &[b""]);
    theora_picture(&mut ogg, 1, 0);
    ogg.page(2, 0, 0, &[&kate_text(0, 40, "Whiplash")]);
    let mut reader = open(ogg.data);
    assert_eq!(reader.tracks().len(), 2);
    let track = &reader.tracks()[1];
    assert_eq!(track.language(), Some("ger"));
    assert_eq!(track.name(), Some("Calypso"));
    assert!(track.is_for_hearing_impaired());
    // The title of a movie is no name of a track.
    assert_eq!(reader.tracks()[0].name(), None);
    assert_eq!(packets(&mut reader).len(), 2);
}

#[test]
fn joined_files() {
    // The same tracks go on, whether the streams have the same numbers or not.
    for serial in [1, 5] {
        let mut ogg = Ogg::default();
        theora(&mut ogg, 1, 30);
        let mut second = Ogg::default();
        theora(&mut second, serial, 20);
        ogg.data.extend(second.data);
        let mut reader = open(ogg.data);
        assert_eq!(reader.tracks().len(), 1);
        assert_eq!(reader.duration(), Some(2000 * MS));
        let packets = packets(&mut reader);
        let expected: Vec<i64> = (0..50).map(|number| number * 40).collect();
        assert_eq!(times(&packets, 0), expected);
        reader.seek(1700 * MS).unwrap();
        let packet = reader.next_packet().unwrap().unwrap();
        assert_eq!((packet.time, packet.data[1]), (Some(1600 * MS), 10));
        reader.seek(500 * MS).unwrap();
        let packet = reader.next_packet().unwrap().unwrap();
        assert_eq!((packet.time, packet.data[1]), (Some(400 * MS), 10));
    }
    // Another track comes with the second file.
    let mut ogg = Ogg::default();
    theora(&mut ogg, 1, 30);
    ogg.page(8, FIRST, 0, &[&ogm_video(b"XVID")]);
    ogg.page(8, 0, 0, &[&[KEY, 1]]);
    ogg.page(8, 0, 1, &[&[0, 2]]);
    let mut reader = open(ogg.data);
    assert_eq!(reader.tracks().len(), 2);
    assert_eq!(times(&packets(&mut reader), 1), [1200, 1240]);
}

#[test]
fn late_stream() {
    let mut ogg = Ogg::default();
    theora(&mut ogg, 1, 10);
    ogg.page(2, FIRST, 0, &[&Ogg::kate("en", 1)]);
    ogg.page(2, 0, 0, &[&kate_text(400, 40, "Whiplash")]);
    for number in 10..20 {
        theora_picture(&mut ogg, 1, number);
    }
    let mut reader = open(ogg.data);
    let packets = packets(&mut reader);
    assert_eq!(reader.tracks().len(), 2);
    let expected: Vec<i64> = (0..20).map(|number| number * 40).collect();
    assert_eq!(times(&packets, 0), expected);
    assert_eq!(times(&packets, 1), [400]);
    assert_eq!(reader.duration(), Some(800 * MS));
}

#[test]
fn late_stream_without_the_end_of_its_header() {
    let mut ogg = Ogg::default();
    theora(&mut ogg, 1, 10);
    ogg.part(2, FIRST, 0, &[255], &[1; 255]);
    ogg.page(3, FIRST, 0, &[&Ogg::kate("en", 1)]);
    ogg.page(3, 0, 0, &[&kate_text(400, 40, "Whiplash")]);
    for number in 10..20 {
        theora_picture(&mut ogg, 1, number);
    }
    let mut reader = open(ogg.data);
    let packets = packets(&mut reader);
    assert_eq!(times(&packets, 0).len(), 20);
    assert_eq!(times(&packets, 1), [400]);
}

#[test]
fn wrong_marks() {
    // Some programs mark pages as the start of a stream that is not one.
    let mut ogg = Ogg::default();
    opus(&mut ogg, 0);
    for number in 1..=200 {
        let flags = if number % 60 == 0 { FIRST } else { 0 };
        let position = if flags == 0 { number * 960 } else { 0 };
        ogg.page(0, flags, position, &[OPUS]);
    }
    let mut reader = open(ogg.data);
    assert_eq!(reader.duration(), Some(4000 * MS - 6_500_000));
    let packets = packets(&mut reader);
    assert_eq!(reader.tracks().len(), 1);
    assert_eq!(packets.len(), 200);
    for (number, packet) in packets.iter().enumerate() {
        assert_eq!(packet.time, Some(number as i64 * 20 * MS - 6_500_000));
    }
}

#[test]
fn lost_and_damaged_pages() {
    let mut ogg = Ogg::default();
    theora(&mut ogg, 1, 5);
    ogg.lose(1);
    for number in 6..10 {
        theora_picture(&mut ogg, 1, number);
    }
    let start = ogg.data.len();
    theora_picture(&mut ogg, 1, 10);
    // Something that is no page.
    ogg.data.extend(b"Moonforge OggS\0 Calypso");
    theora_picture(&mut ogg, 1, 11);
    let whole = ogg.data.clone();
    let expected: Vec<i64> = (0..12).filter(|n| *n != 5).map(|n| n * 40).collect();
    assert_eq!(times(&packets(&mut open(whole)), 0), expected);

    // This only leaves the checksum wrong.
    ogg.data[start - 1] ^= 1;
    let packets = packets(&mut open(ogg.data));
    assert_eq!(packets.len(), 11);
    let damaged: Vec<_> = packets.iter().map(|packet| packet.is_damaged).collect();
    assert_eq!(damaged.iter().filter(|damaged| **damaged).count(), 1);
    assert!(damaged[8]);
}

#[test]
fn packets_in_several_pages() {
    let mut ogg = Ogg::default();
    theora(&mut ogg, 1, 0);
    let large: Vec<u8> = (0..800).map(|number| (number / 4) as u8 & 0x3f).collect();
    ogg.part(1, 0, -1, &[255; 2], &large[..510]);
    ogg.part(1, REST, 1 << 6, &[255, 35], &large[510..]);
    // The rest of the next one is missing.
    ogg.part(1, 0, -1, &[255], &[0x40; 255]);
    ogg.lose(1);
    ogg.part(1, REST, 1 << 6 | 2, &[9, 3], &[0x41; 12]);
    let packets = packets(&mut open(ogg.data));
    assert_eq!(packets.len(), 3);
    assert_eq!(packets[0].data, large);
    assert!(packets[0].is_key && !packets[0].is_damaged);
    assert_eq!((packets[1].data.len(), packets[1].is_damaged), (255, true));
    // What belongs to the missing start is left out.
    assert_eq!((packets[2].data.len(), packets[2].is_damaged), (3, false));
    assert_eq!(packets[2].time, Some(80 * MS));
}

#[test]
fn cut_files() {
    let data = read("clip.ogm");
    let all = packets(&mut open(data.clone()));
    for size in (3000..data.len()).step_by(1777) {
        let packets = packets(&mut open(data[..size].to_vec()));
        assert!(!packets.is_empty());
        // Only the last page of each track is damaged.
        for track in 0..3 {
            let packets = packets.iter().filter(|packet| packet.track == track);
            let damaged: Vec<_> = packets.map(|packet| packet.is_damaged).collect();
            assert!(damaged.is_sorted(), "{size}");
        }
        for packet in packets.iter().filter(|packet| !packet.is_damaged) {
            assert!(all.iter().any(|whole| whole.data == packet.data));
        }
    }
    for size in 0..200 {
        // There is no panic, and an error is fine.
        let _ = Reader::open(std::io::Cursor::new(&data[..size]));
    }
}

/// 20 ms in each packet.
const OPUS: &[u8] = &[0xf8, 0xff, 0xfe];

fn opus(ogg: &mut Ogg, serial: u32) {
    let mut header = b"OpusHead\x01\x02\0\0\x80\xbb\0\0\0\0\0".to_vec();
    // 6.5 ms are not for listening.
    header[10..12].copy_from_slice(&312u16.to_le_bytes());
    ogg.page(serial, FIRST, 0, &[&header]);
    ogg.comments(serial, b"OpusTags", &["LANGUAGE=en"]);
}

#[test]
fn start_and_end_of_opus() {
    let mut ogg = Ogg::default();
    opus(&mut ogg, 4);
    ogg.page(4, 0, 960 * 3, &[OPUS; 3]);
    // Half of the last one is not for listening.
    ogg.page(4, LAST, 960 * 4 + 480, &[OPUS; 2]);
    let mut reader = open(ogg.data);
    assert_eq!(reader.tracks()[0].language(), Some("eng"));
    assert_eq!(reader.duration(), Some(90 * MS - 6_500_000));
    let packets = packets(&mut reader);
    let found: Vec<_> = packets
        .iter()
        .map(|packet| (packet.time.unwrap(), packet.trim_start, packet.trim_end))
        .collect();
    let early = 6_500_000;
    assert_eq!(found[0], (-early, early, 0));
    assert_eq!(found[1], (20 * MS - early, 0, 0));
    assert_eq!(found[4], (80 * MS - early, 0, 10 * MS));
}

#[test]
fn opus_from_the_middle_of_a_broadcast() {
    let mut ogg = Ogg::default();
    opus(&mut ogg, 4);
    for number in 1..=5 {
        ogg.page(4, 0, 48000 * 100 + number * 960, &[OPUS]);
    }
    let packets = packets(&mut open(ogg.data));
    // The decoder needs some samples here too.
    assert_eq!(packets[0].trim_start, 6_500_000);
    assert_eq!(times(&packets, 0), [-6, 13, 33, 53, 73]);
}

#[test]
fn flac_and_speex() {
    let mut info = vec![0; 34];
    // Blocks of 4096 samples, 48000 Hz, 2 channels and 16 bits.
    (info[0], info[2]) = (16, 16);
    info[10..14].copy_from_slice(&(48000u32 << 12 | 1 << 9 | 15 << 4).to_be_bytes());
    let mut header = b"\x7fFLAC\x01\0\0\x01fLaC\0\0\0\x22".to_vec();
    header.extend(&info);
    let mut ogg = Ogg::default();
    ogg.page(1, FIRST, 0, &[&header]);
    let mut speex = b"Speex   1.2".to_vec();
    speex.resize(80, 0);
    for (at, value) in [(36, 16000u32), (48, 1), (56, 320), (64, 2)] {
        speex[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    ogg.page(2, FIRST, 0, &[&speex]);
    ogg.comments(1, b"\x84\0\0\x0d", &["LANGUAGE=sv"]);
    ogg.comments(2, b"", &[]);
    // 4096 samples in each packet.
    let flac = |number: u8| [0xff, 0xf8, 0xca, 0x18, number, 0, 1, 2];
    ogg.page(1, 0, 8192, &[&flac(0), &flac(1)]);
    ogg.page(2, 0, 1280, &[&[1; 20], &[2; 20]]);
    ogg.page(1, LAST, 12288, &[&flac(2)]);
    let mut reader = open(ogg.data);
    let codecs: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
    assert_eq!(codecs, [Codec::Flac, Codec::Speex]);
    // As at the start of a FLAC file, without the other blocks.
    let config = [b"fLaC\x80\0\0\x22", &info[..]].concat();
    assert_eq!(reader.tracks()[0].config(), Some(&config[..]));
    assert_eq!(reader.tracks()[0].language(), Some("swe"));
    let packets = packets(&mut reader);
    assert_eq!(times(&packets, 0), [0, 85, 170]);
    assert_eq!(times(&packets, 1), [0, 40]);
}

#[test]
fn dirac() {
    let unit = |kind: u8, data: &[u8]| {
        let mut out = b"BBCD".to_vec();
        out.push(kind);
        out.extend((13 + data.len() as u32).to_be_bytes());
        out.extend([0; 4]);
        out.extend(data);
        out
    };
    // 1920x1080 with 25 pictures per second.
    let sequence = unit(0, &[0xf4, 0x60]);
    let mut ogg = Ogg::default();
    ogg.page(1, FIRST, 0, &[&sequence]);
    // When they are decoded and shown, in fields.
    for (number, shown) in [(0i64, 0i64), (1, 2), (2, 1)] {
        let mut packet = unit(0x08, &[number as u8; 9]);
        if number == 0 {
            packet = [&sequence[..], &packet].concat();
        }
        let decoded = number * 2 - 2;
        let position = decoded << 31 | (shown * 2 - decoded) << 9;
        ogg.page(1, 0, position, &[&packet]);
    }
    let mut reader = open(ogg.data);
    let track = &reader.tracks()[0];
    assert_eq!(track.codec(), Codec::Dirac);
    let info = track.video().unwrap();
    assert_eq!((info.width, info.height), (1920, 1080));
    let packets = packets(&mut reader);
    assert_eq!(times(&packets, 0), [0, 80, 40]);
    let decoded = packets
        .iter()
        .map(|packet| packet.decode_time.or(packet.time).unwrap() / MS);
    assert!(decoded.eq([-40, 0, 40]));
    assert!(packets[0].is_key && !packets[1].is_key);
}

#[test]
fn seeking() {
    let mut ogg = Ogg::default();
    ogg.page(1, FIRST, 0, &[&Ogg::theora()]);
    ogg.page(2, FIRST, 0, &[&ogm_text()]);
    ogg.comments(1, b"\x81theora", &[]);
    ogg.page(1, 0, 0, &[b"\x82theora"]);
    ogg.comments(2, b"\x03vorbis", &[]);
    for number in 0..3000 {
        theora_picture(&mut ogg, 1, number);
        if number % 25 == 0 {
            let text = format!("\x48\x09{number}\0");
            ogg.page(2, 0, number * 40, &[text.as_bytes()]);
        }
    }
    let mut reader = open(ogg.data);
    assert_eq!(reader.duration(), Some(120_000 * MS));
    for time in [0, 1, 399, 400, 59_999, 60_000, 77_777, 119_990, 500_000] {
        reader.seek(time * MS).unwrap();
        let packets = packets(&mut reader);
        let key = (time / 400 * 400).min(119_600);
        let video = times(&packets, 0);
        assert_eq!(video[0], key, "{time}");
        assert!(packets.iter().find(|p| p.track == 0).unwrap().is_key);
        assert_eq!(video.len() as i64, (120_000 - key) / 40);
        let text = times(&packets, 1);
        let expected = (key + 999) / 1000 * 1000;
        assert_eq!(text.first(), Some(&expected).filter(|t| **t < 120_000));
    }
    reader.select(&[1]);
    reader.seek(60_500 * MS).unwrap();
    let packet = reader.next_packet().unwrap().unwrap();
    assert_eq!((packet.track, packet.time), (1, Some(61_000 * MS)));
}

#[test]
fn seeking_in_clips() {
    for name in ["clip.ogv", "vp8.ogv", "clip.ogm"] {
        let mut reader = open(read(name));
        let all = packets(&mut reader);
        for time in (0..2200).step_by(130) {
            reader.seek(time * MS).unwrap();
            let after = packets(&mut reader);
            let mut keys = all.iter().filter(|p| p.track == 0 && p.is_key);
            let key = keys.rfind(|p| p.time.unwrap() <= time * MS).unwrap();
            for track in 0..reader.tracks().len() {
                let whole: Vec<_> = all.iter().filter(|p| p.track == track).collect();
                let after: Vec<_> = after.iter().filter(|p| p.track == track).collect();
                let whole = &whole[whole.len() - after.len()..];
                for (packet, whole) in after.iter().zip(whole) {
                    assert_eq!(packet.data, whole.data, "{name} {time}");
                    assert_eq!(packet.time, whole.time, "{name} {time}");
                }
                if track == 0 {
                    assert_eq!(after[0].time, key.time, "{name} {time}");
                }
            }
        }
    }
}

#[test]
fn unknown_and_damaged_headers() {
    let mut ogg = Ogg::default();
    ogg.page(1, FIRST, 0, &[b"Moonforge"]);
    // The rest of the header is missing.
    ogg.page(2, FIRST, 0, &[b"\x01video\0\0\0DX50"]);
    ogg.page(1, 0, 0, &[b"Calypso"]);
    ogg.page(2, 0, 0, &[b"\x08Whiplash"]);
    let mut reader = open(ogg.data);
    let kinds: Vec<_> = reader.tracks().iter().map(|track| track.kind()).collect();
    assert_eq!(kinds[0], TrackKind::Other);
    assert_eq!(reader.tracks()[0].codec(), Codec::Other);
    assert_eq!(packets(&mut reader)[0].data, b"Calypso");

    // There is no start of a stream.
    let mut ogg = Ogg::default();
    ogg.page(1, 0, 0, &[b"Moonforge"]);
    let result = Reader::open(std::io::Cursor::new(ogg.data));
    assert!(matches!(result, Err(Error::Invalid(_))));
}

#[test]
fn length_of_one_byte() {
    // Pictures that last for two units.
    let mut ogg = Ogg::default();
    ogg.page(1, FIRST, 0, &[&ogm_video(b"DIV3")]);
    for number in 0..4 {
        ogg.page(1, 0, number * 2, &[&[KEY | LENGTH_1, 2, 9]]);
    }
    let packets = packets(&mut open(ogg.data));
    assert_eq!(times(&packets, 0), [0, 80, 160, 240]);
}
