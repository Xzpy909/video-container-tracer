//! Reads GXF and LXF files that are made by hand.

mod common;

use common::{Dv, File, Gxf, Lxf, mpeg2, open, packets};
use video_container_tracer::{Codec, Format, Packet, TrackKind};

/// Pictures in decoding order, with when they are shown.
const PICTURES: [(char, i64); 12] = [
    ('I', 0),
    ('P', 3),
    ('B', 1),
    ('B', 2),
    ('P', 6),
    ('B', 4),
    ('B', 5),
    ('I', 9),
    ('B', 7),
    ('B', 8),
    ('P', 10),
    ('P', 11),
];

const FRAME: i64 = 40_000_000;

fn of_track(packets: &[Packet], track: usize) -> Vec<&Packet> {
    packets
        .iter()
        .filter(|packet| packet.track == track)
        .collect()
}

fn check_pictures(packets: &[Packet]) {
    let video = of_track(packets, 0);
    assert_eq!(video.len(), PICTURES.len());
    for (index, (packet, (kind, shown))) in video.iter().zip(PICTURES).enumerate() {
        assert_eq!(packet.time, Some(shown * FRAME), "{index}");
        assert_eq!(packet.is_key, kind == 'I');
        assert_eq!(packet.data, mpeg2(kind, index as u16, 101 + index));
        assert!(!packet.is_damaged);
    }
}

/// Seeks to many times, and compares with all packets.
fn check_seeking(reader: &mut File, all: &[Packet]) {
    for time in (-1..14).map(|time| time * 37_000_000) {
        reader.select(&[0, 1]);
        reader.seek(time).unwrap();
        let rest = packets(reader);
        let mut keys = all.iter().filter(|p| p.track == 0 && p.is_key);
        let first_key = keys.clone().next().unwrap();
        let best = keys
            .rfind(|key| key.time.unwrap() <= time)
            .unwrap_or(first_key);
        assert_eq!(of_track(&rest, 0)[0], best, "{time}");
        assert!(of_track(all, 0).ends_with(&of_track(&rest, 0)));
        let needed = |packet: &&&Packet| packet.time.zip(packet.duration).unwrap();
        let sound = of_track(all, 1);
        let ends_after = |packet: &&&Packet| {
            let (start, duration) = needed(packet);
            start + duration > best.time.unwrap()
        };
        let first = sound.iter().find(ends_after);
        assert_eq!(of_track(&rest, 1).first(), first, "{time}");
    }
}

fn gxf() -> Gxf {
    let mut gxf = Gxf::default();
    gxf.map(&[(12, 0, &[(0x50, 6), (0x52, 2)]), (10, 1, &[]), (8, 2, &[])]);
    // Starts an hour after 0. Only the end of the first packet with sound is part of it.
    const START: u32 = 180_000;
    gxf.media(8, 2, START, 504, &[3; 4112]);
    gxf.sound(1, START, [22_768, 32_768], 1);
    for (index, (kind, _)) in PICTURES.into_iter().enumerate() {
        let index = index as u32;
        if index == 5 {
            // 10000 samples are 10.4 fields.
            gxf.sound(1, START + 11, [0, 32_768], 2);
            gxf.map(&[(12, 0, &[])]);
        }
        let picture = mpeg2(kind, index as u16, 101 + index as usize);
        gxf.mpeg(0, START + 2 * index, &picture);
    }
    gxf.packet(0xfb, &[]);
    gxf
}

#[test]
fn gxf_with_mpeg2() {
    let data = gxf().data;
    assert_eq!(Format::detect(&data[..2048]), Some(Format::Gxf));
    let mut reader = open(data);
    let [video, sound, times] = reader.tracks() else {
        panic!("wrong number of tracks");
    };
    assert_eq!(
        (video.codec(), video.stream_type()),
        (Codec::Mpeg2Video, 12)
    );
    let info = video.video().unwrap();
    assert_eq!((info.width, info.height), (720, 576));
    let info = sound.audio().unwrap();
    assert_eq!((info.channels, info.sample_rate), (1, 48000));
    assert_eq!((times.kind(), times.id()), (TrackKind::Other, 2));
    let all = packets(&mut reader);
    check_pictures(&all);
    let sound = of_track(&all, 1);
    let details: Vec<_> = sound
        .iter()
        .map(|p| (p.time.unwrap(), p.data.len()))
        .collect();
    // The second one follows without a gap, although its time is rounded.
    assert_eq!(details, [(0, 20_000), (208_333_333, 65_536)]);
    assert_eq!(reader.duration(), Some(891_000_000));
    check_seeking(&mut reader, &all);
    assert_eq!(all[0].data.len(), 4112);
}

#[test]
fn gxf_with_dv_and_other_tracks() {
    let dv = Dv {
        is_50: true,
        samples: 1920,
        ..Dv::default()
    };
    let mut gxf = Gxf::default();
    // Nothing tells the frame rate but the kind of the track.
    gxf.map(&[(14, 0, &[])]);
    let frame = dv.frame(5, |_, _, _| 0);
    // Filled up to a multiple of 4096.
    let mut padded = frame.clone();
    padded.resize(147_456, 0);
    for time in 0..3 {
        gxf.media(14, 0, time * 2, 36 << 24, &padded);
    }
    // Fields of Motion JPEG with a header that decoders do not know.
    gxf.media(4, 7, 4, 1 << 24, &[1; 668]);
    let mut reader = open(gxf.data);
    let all = packets(&mut reader);
    assert_eq!(all.len(), 4);
    assert!(all[1].data == frame);
    assert_eq!(all[2].time, Some(2 * FRAME));
    let other = &reader.tracks()[1];
    assert_eq!(
        (other.codec(), other.kind(), other.id()),
        (Codec::Other, TrackKind::Video, 7)
    );
}

/// The unit of time is a frame for progressive video.
#[test]
fn gxf_with_progressive_video() {
    let mut gxf = Gxf::default();
    gxf.map(&[(20, 0, &[(0x50, 8), (0x52, 1)])]);
    for time in 0..3 {
        gxf.media(20, 0, time, 0, &mpeg2('I', 0, 50));
    }
    let times: Vec<_> = packets(&mut open(gxf.data))
        .iter()
        .map(|p| p.time.unwrap())
        .collect();
    assert_eq!(times, [0, 41_708_333, 83_416_667]);
}

#[test]
fn damaged_gxf() {
    let data = gxf().data;
    let whole = packets(&mut open(data.clone()));
    let place = |index: usize| of_track(&whole, 0)[index].offset as usize;
    let mut damaged = data.clone();
    // A size that is too large, and one that is too small.
    damaged[place(2) + 7] = 9;
    damaged[place(8) + 9] = 40;
    let found = packets(&mut open(damaged));
    assert_eq!(found.len(), whole.len());
    let same = found
        .iter()
        .zip(&whole)
        .filter(|(found, whole)| found == whole);
    assert_eq!(same.count(), whole.len() - 1);
    assert!(of_track(&found, 0)[8].is_damaged);
    // Cut off in a picture.
    let mut cut = data;
    cut.truncate(place(11) + 50);
    let found = packets(&mut open(cut));
    let video = of_track(&found, 0);
    assert_eq!((video.len(), video[11].data.len()), (12, 18));
    assert!(video[11].is_damaged && !video[10].is_damaged);
}

#[test]
fn lxf() {
    // In older files, the times are fields, and only the sound tells how long these are.
    for (version, picture, start) in [(0, 2, 138_725), (1, 28_800, 5 << 32)] {
        let mut lxf = Lxf::new(version);
        for (index, (kind, _)) in PICTURES.into_iter().enumerate() {
            let time = start + picture * index as u64;
            let number = "IPB".find(kind).unwrap() as u32;
            let number = if number == 0 { 0 } else { number + 1 };
            lxf.video(
                2,
                time,
                picture,
                number,
                &mpeg2(kind, index as u16, 101 + index),
            );
            if index % 4 == 0 {
                let channels = [[1; 7680 * 2], [2; 7680 * 2], [3; 7680 * 2]];
                let channels = channels.each_ref().map(|channel| &channel[..]);
                lxf.sound(16, time, picture * 4, &channels);
            }
        }
        assert_eq!(Format::detect(&lxf.data[..2048]), Some(Format::Lxf));
        let mut reader = open(lxf.data);
        assert_eq!(reader.format(), Format::Lxf);
        let [video, sound] = reader.tracks() else {
            panic!("wrong number of tracks");
        };
        assert_eq!(video.codec(), Codec::Mpeg2Video);
        let info = sound.audio().unwrap();
        assert_eq!((info.channels, info.pcm.unwrap().bits), (3, 16));
        let all = packets(&mut reader);
        check_pictures(&all);
        let sound = of_track(&all, 1);
        let times: Vec<_> = sound.iter().map(|packet| packet.time.unwrap()).collect();
        assert_eq!(times, [0, 4 * FRAME, 8 * FRAME]);
        assert_eq!(sound[0].data[..8], [1, 1, 2, 2, 3, 3, 1, 1]);
        assert_eq!(sound[0].data.len(), 3 * 7680 * 2);
        assert_eq!(reader.duration(), Some(12 * FRAME));
        check_seeking(&mut reader, &all);
    }
}

#[test]
fn damaged_lxf() {
    let dv = Dv::default();
    let mut lxf = Lxf::new(0);
    for number in 0..4 {
        let frame = dv.frame(number, |_, _, _| 0);
        lxf.video(4, u64::from(number) * 2, 2, 0, &frame);
    }
    let whole = packets(&mut open(lxf.data.clone()));
    let times: Vec<_> = whole.iter().map(|packet| packet.time.unwrap()).collect();
    // The video tells the frame rate here.
    assert_eq!(times, [0, 33_366_667, 66_733_333, 100_100_000]);
    // The checksum of the second one is wrong.
    lxf.data[whole[1].offset as usize + 30] ^= 1;
    let found = packets(&mut open(lxf.data));
    let numbers: Vec<_> = found.iter().map(|packet| packet.data[1000]).collect();
    assert_eq!(numbers, [0, 2, 3]);
    assert_eq!(found[1], whole[2]);
}
