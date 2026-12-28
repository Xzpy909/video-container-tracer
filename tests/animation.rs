//! Reads Bink, Smacker, FLIC and ANIM files that are made by hand.

mod common;

use common::{
    File, Smacker, anim, anim_frame, anim_header, anim_sound, bink, flic, flic_chunk, flic_picture,
    iff_chunk, open, packets,
};
use video_container_tracer::{Codec, Format, Packet};

const MS: i64 = 1_000_000;

fn of_track(packets: &[Packet], track: usize) -> Vec<&Packet> {
    packets
        .iter()
        .filter(|packet| packet.track == track)
        .collect()
}

/// When packets start and end, in milliseconds.
fn times(packets: &[&Packet]) -> Vec<(i64, i64)> {
    let times = packets.iter().map(|packet| {
        let (start, duration) = (packet.time.unwrap(), packet.duration.unwrap());
        (start / MS, (start + duration) / MS)
    });
    times.collect()
}

fn end(packet: &Packet) -> i64 {
    packet.time.unwrap() + packet.duration.unwrap()
}

/// Seeks to many times, and compares with all packets.
fn check_seeking(reader: &mut File) {
    let count = reader.tracks().len();
    let every: Vec<usize> = (0..count).collect();
    reader.select(&every);
    reader.seek(0).unwrap();
    let all = packets(reader);
    let last = all.iter().map(end).max().unwrap();
    for time in (-1..12).map(|step| step * last / 10) {
        reader.select(&every);
        reader.seek(time).unwrap();
        let rest = packets(reader);
        let mut keys = all.iter().filter(|p| p.track == 0 && p.is_key);
        let first_key = keys.clone().next().unwrap();
        let best = keys.rfind(|key| key.time.unwrap() <= time);
        let best = best.unwrap_or(first_key);
        assert_eq!(of_track(&rest, 0)[0], best, "{time}");
        assert!(of_track(&all, 0).ends_with(&of_track(&rest, 0)));
        for track in 1..count {
            let sound = of_track(&all, track);
            let needed = sound.iter().filter(|p| end(p) > best.time.unwrap());
            let needed: Vec<&Packet> = needed.copied().collect();
            assert_eq!(of_track(&rest, track), needed, "{time}");

            reader.select(&[track]);
            reader.seek(time).unwrap();
            let rest = packets(reader);
            let first = sound.iter().rposition(|p| p.time.unwrap() <= time);
            let expected = &sound[first.unwrap_or(0)..];
            assert_eq!(of_track(&rest, track), expected, "{time}");
        }
    }
}

/// Sound with its size after decoding.
fn sound(size: u32, contents: u8, count: usize) -> Vec<u8> {
    let mut data = size.to_le_bytes().to_vec();
    data.resize(4 + count, contents);
    data
}

fn with_size(data: &[u8], added: usize) -> Vec<u8> {
    let size = (data.len() + added) as u32;
    [&size.to_le_bytes(), data].concat()
}

/// Ten frames with 40 ms. The sound comes 200 ms earlier than the pictures.
fn bink_frames() -> Vec<(bool, Vec<u8>)> {
    let frames = (0..10u8).map(|number| {
        let size = match number {
            0 => 4 * 1764 * 6,
            1..=4 => 4 * 1764,
            _ => 0,
        };
        let mut data = match size {
            0 => with_size(&[], 0),
            _ => with_size(&sound(size, number, 10), 0),
        };
        data.extend(with_size(&sound(1600, 100 + number, 4), 0));
        data.extend([200 + number; 30]);
        (number % 4 == 1, data)
    });
    frames.collect()
}

const BINK_SOUNDS: [(u16, u16, u32); 2] = [(44100, 0x7000, 3), (20000, 0x4000, 9)];

#[test]
fn bink_with_two_sound_tracks() {
    for version in *b"bik" {
        let data = bink(version, &BINK_SOUNDS, &bink_frames());
        assert_eq!(Format::detect(&data), Some(Format::Bink));
        let mut reader = open(data);
        assert_eq!(reader.duration(), Some(400 * MS));
        let [video, first, second] = reader.tracks() else {
            panic!("wrong number of tracks");
        };
        assert_eq!(video.codec(), Codec::BinkVideo);
        assert_eq!(video.fourcc(), Some([b'B', b'I', b'K', version]));
        assert_eq!(video.config(), Some(&[0, 0, 0x10, 0x10][..]));
        let info = video.video().unwrap();
        let info = (info.width, info.height, info.pixel_aspect);
        assert_eq!(info, (640, 480, Some((1, 2))));
        assert_eq!((first.codec(), first.id()), (Codec::BinkAudioDct, 3));
        assert_eq!((second.codec(), second.id()), (Codec::BinkAudioRdft, 9));
        assert_eq!(first.config(), Some(&[b'B', b'I', b'K', version][..]));
        let info = first.audio().unwrap();
        assert_eq!((info.channels, info.sample_rate), (2, 44100));
        assert_eq!(second.audio().unwrap().channels, 1);

        let all = packets(&mut reader);
        let video = of_track(&all, 0);
        let expected: Vec<_> = (0..10).map(|n| (n * 40, n * 40 + 40)).collect();
        assert_eq!(times(&video), expected);
        assert_eq!(video[2].data, [202; 30]);
        let keys: Vec<bool> = video.iter().take(6).map(|p| p.is_key).collect();
        assert_eq!(keys, [true, true, false, false, false, true]);
        let first = of_track(&all, 1);
        let expected = [(0, 240), (240, 280), (280, 320), (320, 360), (360, 400)];
        assert_eq!(times(&first), expected);
        assert_eq!(first[1].data, sound(4 * 1764, 1, 10));
        assert_eq!(of_track(&all, 2).len(), 10);
        check_seeking(&mut reader);
    }
}

#[test]
fn bink_in_smush_and_damaged() {
    let file = bink(b'i', &BINK_SOUNDS, &bink_frames());
    let expected = packets(&mut open(file.clone()));
    let mut data = b"SMUS".to_vec();
    data.resize(1024, 0);
    data.extend(&file);
    let mut reader = open(data);
    assert_eq!(reader.format(), Format::Bink);
    let mut all = packets(&mut reader);
    for packet in &mut all {
        packet.offset -= 1024;
    }
    assert_eq!(all, expected);

    // Cut off in the last picture.
    let all = packets(&mut open(file[..file.len() - 7].to_vec()));
    assert_eq!(all.len(), expected.len());
    let last = all.last().unwrap();
    assert_eq!((last.data.len(), last.is_damaged), (23, true));

    // The place of the third frame is wrong, so it and the one before are lost.
    let mut data = file;
    let table = 44 + 2 * 12;
    data[table + 8..table + 12].fill(0);
    let video = packets(&mut open(data));
    let video: Vec<_> = of_track(&video, 0).iter().map(|p| p.data[0]).collect();
    assert_eq!(video, [200, 203, 204, 205, 206, 207, 208, 209]);
}

/// A new palette that starts with a color, copies some colors, and keeps the rest.
fn palette(first: u8) -> Vec<u8> {
    vec![2, first, 1, 63, 0x41, 0, 0xff, 0xfc]
}

fn smacker() -> Smacker {
    let mut smacker = Smacker {
        time: -5000,
        flags: 1 | 4,
        ..Smacker::default()
    };
    // Compressed stereo with 16 bits, and mono with 8 bits that is not compressed.
    smacker.sounds[0] = 0xf000_0000 | 22050;
    smacker.sounds[2] = 0x4000_0000 | 8000;
    for number in 0..80u8 {
        let mut data = Vec::new();
        let mut has = 0b1010;
        if number % 2 == 0 {
            data.extend(palette(number / 2));
            has |= 1;
        }
        let size = if number == 0 { 22050 } else { 4412 };
        data.extend(with_size(&sound(size, number, 8), 4));
        data.extend(with_size(&[number; 400], 4));
        data.extend([number; 12]);
        smacker.frames.push((number % 20 == 0, has, data));
    }
    smacker
}

#[test]
fn smacker_with_palettes_and_sound() {
    let data = smacker().write();
    assert_eq!(Format::detect(&data), Some(Format::Smacker));
    let mut reader = open(data);
    // The last frame is for repeating.
    assert_eq!(reader.duration(), Some(79 * 50 * MS));
    let [video, first, second] = reader.tracks() else {
        panic!("wrong number of tracks");
    };
    assert_eq!(video.codec(), Codec::SmackerVideo);
    assert_eq!(video.fourcc(), Some(*b"SMK2"));
    let sizes = [11u32, 12, 13, 14].map(u32::to_le_bytes);
    let config = [sizes.as_flattened(), &Smacker::TREES].concat();
    assert_eq!(video.config(), Some(&config[..]));
    assert_eq!(video.video().unwrap().pixel_aspect, Some((1, 2)));
    assert_eq!((first.codec(), first.id()), (Codec::SmackerAudio, 0));
    assert_eq!(first.audio().unwrap().channels, 2);
    assert_eq!((second.codec(), second.id()), (Codec::Pcm, 2));
    let pcm = second.audio().unwrap().pcm.unwrap();
    assert_eq!((pcm.bits, pcm.is_signed), (8, false));

    let all = packets(&mut reader);
    let video = of_track(&all, 0);
    assert_eq!(video.len(), 79);
    for (number, packet) in video.iter().enumerate() {
        let is_changed = number % 2 == 0;
        let flags = u8::from(is_changed) | u8::from(number % 20 == 0) << 1;
        assert_eq!(packet.data[0], flags);
        assert_eq!(packet.data.len(), 769 + 12);
        // Colors have 6 bits in the file. The next two are from the palette before.
        let color = |change: usize| [(change as u8) << 2 | change as u8 >> 4, 4, 255];
        let change = number / 2;
        assert_eq!(packet.data[1..4], color(change));
        let before = if change == 0 {
            [0; 3]
        } else {
            color(change - 1)
        };
        assert_eq!(packet.data[4..7], before);
        assert_eq!(packet.data[769..], [number as u8; 12]);
        assert!(!packet.is_damaged);
    }
    let first = of_track(&all, 1);
    assert_eq!(times(&first)[..2], [(0, 249), (249, 300)]);
    assert_eq!(first[3].data, sound(4412, 3, 8));
    let second = of_track(&all, 2);
    assert_eq!(times(&second)[..2], [(0, 50), (50, 100)]);
    assert_eq!(second[1].data, [1; 400]);
    check_seeking(&mut reader);
}

#[test]
fn smacker_with_other_times_and_sound() {
    for (time, expected) in [(67, 67), (0, 100), (-10_000, 100)] {
        let mut smacker = Smacker {
            time,
            ..Smacker::default()
        };
        smacker.sounds[6] = 0xc800_0000 | 44100;
        smacker.sounds[1] = 0xc400_0000 | 44100;
        smacker.frames = vec![(true, 0, vec![1; 8]); 2];
        // This sound track is not in the header.
        let data = [with_size(&[9; 4], 4), vec![2; 4]].concat();
        smacker.frames.push((false, 0b1000, data));
        let mut reader = open(smacker.write());
        let codecs: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
        let (dct, rdft) = (Codec::BinkAudioDct, Codec::BinkAudioRdft);
        assert_eq!(codecs, [Codec::SmackerVideo, dct, rdft]);
        let all = packets(&mut reader);
        assert_eq!(all.len(), 3);
        assert_eq!(all[2].time, Some(2 * expected * MS));
        assert_eq!(all[2].data[769..], [2; 4]);
    }
}

fn whole_picture(number: u8) -> Vec<u8> {
    let mut colors = vec![1, 0, 0, 0];
    colors.resize(4 + 768, number);
    flic_picture(&[(4, &colors), (15, &[number; 100])])
}

fn change(number: u8) -> Vec<u8> {
    flic_picture(&[(7, &[number; 50])])
}

/// With a chunk of settings at the start, and a picture at the end for repeating.
fn flic_chunks() -> Vec<Vec<u8>> {
    let settings = flic_chunk(0xf100, &[1; 20]);
    let mut chunks = vec![settings, whole_picture(0), change(1)];
    // Without its colors, a picture is not a key.
    chunks.push(flic_picture(&[(15, &[2; 100])]));
    chunks.extend([whole_picture(3), flic_picture(&[]), change(5)]);
    chunks
}

#[test]
fn flic_of_all_kinds() {
    let chunks = flic_chunks();
    for (kind, duration, aspect) in [
        (0xaf11, 500 * MS, None),
        (0xaf12, 35 * MS, Some((5, 6))),
        (0xaf44, 35 * MS, Some((5, 6))),
    ] {
        let data = flic(kind, 5, 7, &chunks);
        assert_eq!(Format::detect(&data), Some(Format::Flic));
        let mut reader = open(data.clone());
        assert_eq!(reader.duration(), Some(duration));
        let track = &reader.tracks()[0];
        assert_eq!(track.codec(), Codec::Flic);
        assert_eq!(track.config(), Some(&data[..128]));
        assert_eq!(track.video().unwrap().pixel_aspect, aspect);
        let all = packets(&mut reader);
        let contents: Vec<_> = all.iter().map(|packet| &packet.data).collect();
        assert_eq!(contents, chunks[1..6].iter().collect::<Vec<_>>());
        let keys: Vec<bool> = all.iter().map(|packet| packet.is_key).collect();
        assert_eq!(keys, [true, false, false, true, false]);
        check_seeking(&mut reader);

        // The end is missing, and with it the picture for repeating.
        let end = data.len() - chunks[6].len() - 5;
        let all = packets(&mut open(data[..end].to_vec()));
        assert_eq!(all.len(), 5);
        assert!(all[4].is_damaged && !all[3].is_damaged);
    }
}

#[test]
fn flic_with_a_short_header() {
    let mut chunks = flic_chunks()[1..].to_vec();
    // The first picture says that it is larger than it is.
    chunks[0][0] += 90;
    let mut data = flic(0xaf12, 5, 0, &[]);
    data.truncate(12);
    data.extend(chunks.concat());
    let mut reader = open(data);
    assert_eq!(reader.format(), Format::Flic);
    let track = &reader.tracks()[0];
    assert_eq!(track.config().unwrap().len(), 12);
    let info = track.video().unwrap();
    assert_eq!((info.width, info.pixel_aspect), (320, None));
    let all = packets(&mut reader);
    let contents: Vec<_> = all.iter().map(|packet| &packet.data).collect();
    assert_eq!(contents, chunks[..5].iter().collect::<Vec<_>>());
    assert_eq!(reader.duration(), Some(5 * 5 * 1_000_000_000 / 70));
}

#[test]
fn flic_with_a_damaged_part() {
    let mut chunks = flic_chunks();
    // Bytes are missing in the middle of the second picture.
    chunks[2].drain(20..40);
    let all = packets(&mut open(flic(0xaf12, 5, 7, &chunks)));
    assert_eq!(all.len(), 5);
    assert_eq!(all[2].data, chunks[3]);
    assert_eq!(all[1].data, chunks[2]);
    assert!(all[1].is_damaged && !all[2].is_damaged);
}

#[test]
fn flic_with_sound() {
    let mut chunks = Vec::new();
    for number in 0..8u8 {
        // The size does not include a second header.
        let mut sound = flic_chunk(0xaaaa, &[0; 10]);
        sound[..4].copy_from_slice(&2205u32.to_le_bytes());
        sound.extend([number; 2205]);
        chunks.push(sound);
        chunks.push(if number % 3 == 0 {
            whole_picture(number)
        } else {
            change(number)
        });
    }
    // The time in the header is wrong in these files.
    let mut reader = open(flic(0xaf12, 7, 1, &chunks));
    assert_eq!(reader.duration(), Some(700 * MS));
    let info = reader.tracks()[1].audio().unwrap();
    assert_eq!((info.channels, info.sample_rate), (1, 22050));
    let all = packets(&mut reader);
    let (video, sound) = (of_track(&all, 0), of_track(&all, 1));
    assert_eq!((video.len(), sound.len()), (7, 7));
    for (number, (picture, sound)) in video.iter().zip(sound).enumerate() {
        assert_eq!(picture.data, chunks[number * 2 + 1]);
        assert_eq!(sound.data, [number as u8; 2205]);
        assert_eq!((sound.time, picture.time), (picture.time, sound.time));
    }
    check_seeking(&mut reader);
}

fn body(number: u8) -> Vec<Vec<u8>> {
    let colors = iff_chunk(b"CMAP", &[number; 96]);
    vec![anim_header(), colors, iff_chunk(b"BODY", &[number; 81])]
}

fn delta(number: u8) -> Vec<Vec<u8>> {
    vec![iff_chunk(b"DLTA", &[number; 30])]
}

#[test]
fn anim_with_times() {
    // Two whole pictures in the middle are enough for changes that follow.
    let mut frames = vec![anim_frame(None, &body(0))];
    for (number, time) in [6, 6, 12, 6, 6, 30].into_iter().enumerate() {
        let number = number as u8 + 1;
        let chunks = match number {
            3 | 4 => body(number),
            _ => delta(number),
        };
        frames.push(anim_frame(Some(time), &chunks));
    }
    let data = anim(&frames);
    assert_eq!(Format::detect(&data), Some(Format::Anim));
    let mut reader = open(data);
    let track = &reader.tracks()[0];
    assert_eq!((track.codec(), track.config()), (Codec::Anim, None));
    let info = track.video().unwrap();
    let info = (info.width, info.height, info.pixel_aspect);
    assert_eq!(info, (320, 200, Some((10, 11))));
    let all = packets(&mut reader);
    // The time of a picture is how long the one before was shown.
    let video: Vec<&Packet> = all.iter().collect();
    let expected = [
        (0, 100),
        (100, 200),
        (200, 400),
        (400, 500),
        (500, 600),
        (600, 1100),
        (1100, 1600),
    ];
    assert_eq!(times(&video), expected);
    let keys: Vec<bool> = all.iter().map(|packet| packet.is_key).collect();
    assert_eq!(keys, [true, false, false, true, false, false, false]);
    for (packet, frame) in all.iter().zip(&frames) {
        assert_eq!(packet.data, frame[8..]);
    }
    check_seeking(&mut reader);
}

#[test]
fn anim_for_repeating() {
    // The last two pictures lead back to the start. Either the number of pictures or
    // the order tells.
    let changes = (1..6).map(|number| anim_frame(Some(0), &delta(number)));
    let mut first = body(0);
    let order = [0, 1, 0, 60, 0, 4, 0, 3, 0, 1, 255, 255];
    let order_chunk = iff_chunk(b"ANSQ", &order);
    let changes: Vec<_> = changes.collect();
    let with_order = [vec![anim_frame(None, &first)], changes.clone()].concat();
    let mut with_order = anim(&with_order);
    with_order.extend(&order_chunk);
    first.insert(1, iff_chunk(b"DPAN", &[0, 4, 0, 4, 0, 0, 0, 0]));
    let with_count = anim(&[vec![anim_frame(None, &first)], changes].concat());
    for (data, config) in [(with_order, Some(&order[..])), (with_count, None)] {
        let mut reader = open(data);
        assert_eq!(reader.tracks()[0].config(), config);
        assert_eq!(packets(&mut reader).len(), 4);
        // Nothing tells how long a picture lasts.
        assert_eq!(reader.duration(), Some(4 * 4 * 1_000_000_000 / 60 + 1));
    }
}

#[test]
fn anim_with_sound() {
    // Both channels, one after the other, for 100 ms.
    let sound = |number: u8| {
        let data = [[number; 1000], [100 + number; 1000]].concat();
        iff_chunk(b"SBDY", &data)
    };
    let mut first = body(0);
    first.extend([anim_sound(2, 10_000), sound(0)]);
    let mut frames = vec![anim_frame(Some(6), &first)];
    for number in 1..5 {
        let mut chunks = vec![sound(number)];
        chunks.extend(delta(number));
        frames.push(anim_frame(Some(6), &chunks));
    }
    // Some program forgot to count the rest of the sound at the end.
    let mut last = anim_frame(Some(6), &[sound(5)]);
    last[4..8].copy_from_slice(&500u32.to_be_bytes());
    frames.push(last);
    let mut reader = open(anim(&frames));
    assert_eq!(reader.duration(), Some(600 * MS));
    let info = reader.tracks()[1].audio().unwrap();
    assert_eq!((info.channels, info.sample_rate), (2, 10_000));
    assert!(info.pcm.unwrap().is_signed);
    let all = packets(&mut reader);
    let expected: Vec<_> = (0..6).map(|n| (n * 100, n * 100 + 100)).collect();
    assert_eq!(times(&of_track(&all, 0)), expected[..5]);
    let sound = of_track(&all, 1);
    assert_eq!(times(&sound), expected);
    for (number, packet) in sound.iter().enumerate() {
        let number = number as u8;
        assert_eq!(packet.data, [number, 100 + number].repeat(1000));
        assert!(!packet.is_damaged);
    }
    check_seeking(&mut reader);
}

#[test]
fn anim_with_a_damaged_part() {
    let mut frames = vec![anim_frame(None, &body(0))];
    frames.extend((1..5).map(|number| anim_frame(Some(6), &delta(number))));
    frames.insert(2, vec![0; 1001]);
    let mut data = anim(&frames);
    data.truncate(data.len() - 9);
    let all = packets(&mut open(data));
    assert_eq!(all.len(), 5);
    assert_eq!(all[2].data, frames[3][8..]);
    assert!(all[4].is_damaged && !all[3].is_damaged);
}

#[test]
fn others_are_not_detected() {
    let picture = iff_chunk(b"FORM", &[&b"ILBM"[..], &body(0).concat()].concat());
    assert_eq!(Format::detect(&picture), None);
    // Bink 2 is another format.
    let mut data = bink(b'i', &[], &[(true, vec![1; 9])]);
    data[..4].copy_from_slice(b"KB2i");
    assert_eq!(Format::detect(&data), None);
    let mut data = flic(0xaf12, 5, 7, &flic_chunks());
    data[132..134].fill(0);
    assert_eq!(Format::detect(&data), None);
}
