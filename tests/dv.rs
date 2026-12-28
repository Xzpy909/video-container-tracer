//! Reads DV that is made by hand, on its own and in AVI.

mod common;

use common::{Avi, AviIndex, Dv, open, packets};
use video_container_tracer::{Codec, Format, Packet, TrackKind};

/// A sample that is different from those next to it.
fn sample(track: usize, side: usize, number: usize) -> i16 {
    (number * 7 + side * 3000 + track * 5000) as i16
}

/// The sound of a frame, as it should come out.
fn sound(track: usize, samples: usize, of: impl Fn(usize, usize, usize) -> i16) -> Vec<u8> {
    let all = (0..samples).flat_map(|number| [0, 1].map(|side| of(track, side, number)));
    all.flat_map(i16::to_le_bytes).collect()
}

fn of_track(packets: &[Packet], track: usize) -> Vec<&Packet> {
    packets
        .iter()
        .filter(|packet| packet.track == track)
        .collect()
}

#[test]
fn sound_of_all_systems() {
    let dv = Dv::default();
    for (dv, size, tracks) in [
        (dv, (720, 480), 1),
        (
            Dv {
                is_50: true,
                samples: 1920,
                ..dv
            },
            (720, 576),
            1,
        ),
        (
            Dv {
                rate: 1,
                samples: 1471,
                ..dv
            },
            (720, 480),
            1,
        ),
        (Dv { channels: 2, ..dv }, (720, 480), 2),
        (
            Dv {
                channels: 4,
                is_50: true,
                samples: 1919,
                ..dv
            },
            (1440, 1080),
            4,
        ),
    ] {
        let data = [dv.frame(1, sample), dv.frame(2, sample)].concat();
        assert_eq!(Format::detect(&data[..2048]), Some(Format::Dv));
        let mut reader = open(data.clone());
        assert_eq!(reader.format(), Format::Dv);
        assert_eq!(reader.tracks().len(), tracks + 1, "{dv:?}");
        let video = &reader.tracks()[0];
        assert_eq!((video.codec(), video.kind()), (Codec::Dv, TrackKind::Video));
        let info = video.video().unwrap();
        assert_eq!((info.width, info.height), size);
        for track in &reader.tracks()[1..] {
            let info = track.audio().unwrap();
            let rate = [48000, 44100][usize::from(dv.rate)];
            assert_eq!((info.channels, info.sample_rate), (2, rate));
            assert_eq!(info.pcm.unwrap().bits, 16);
        }
        let all = packets(&mut reader);
        let frame = if dv.is_50 { 40_000_000 } else { 33_366_667 };
        assert_eq!(
            reader.duration(),
            Some(if dv.is_50 { 80_000_000 } else { 66_733_333 })
        );
        for (packet, data) in of_track(&all, 0).iter().zip(data.chunks(dv.size())) {
            assert!(packet.data == data && packet.is_key && !packet.is_damaged);
            assert_eq!(packet.duration, Some(frame));
        }
        for track in 0..tracks {
            let found = of_track(&all, track + 1);
            assert_eq!(found.len(), 2);
            assert_eq!(found[1].time, Some(frame));
            assert!(found[1].data == sound(track, dv.samples, sample), "{dv:?}");
        }
    }
}

#[test]
fn shape_of_pixels() {
    for (is_50, is_wide, aspect) in [
        (false, false, (8, 9)),
        (false, true, (32, 27)),
        (true, false, (16, 15)),
        (true, true, (64, 45)),
    ] {
        let samples = if is_50 { 1920 } else { 1602 };
        let dv = Dv {
            is_50,
            is_wide,
            samples,
            ..Dv::default()
        };
        let reader = open(dv.frame(0, sample));
        assert_eq!(
            reader.tracks()[0].video().unwrap().pixel_aspect,
            Some(aspect)
        );
    }
}

/// Cameras leave space for a second track, which most tapes do not use.
#[test]
fn second_track_of_12_bits() {
    let dv = Dv {
        rate: 2,
        has_12_bits: true,
        samples: 1067,
        ..Dv::default()
    };
    // These are the same in 16 bits.
    let used = |track: usize, side: usize, number: usize| (number % 500 + side + track) as i16;
    let unused = |track, side, number| {
        if track == 0 {
            used(track, side, number)
        } else {
            0
        }
    };
    let expected = |track| sound(track, 1067, used);

    let mut reader = open([dv.frame(1, unused), dv.frame(2, unused)].concat());
    assert_eq!(reader.tracks().len(), 2);
    let all = packets(&mut reader);
    assert_eq!(all.len(), 4);
    assert!(all[1].data == expected(0));
    assert_eq!(reader.tracks()[1].audio().unwrap().sample_rate, 32000);

    let frames = [dv.frame(1, unused), dv.frame(2, used), dv.frame(3, unused)];
    let mut reader = open(frames.concat());
    assert_eq!(reader.tracks().len(), 3);
    let all = packets(&mut reader);
    assert!(
        of_track(&all, 1)
            .iter()
            .all(|packet| packet.data == expected(0))
    );
    let second = of_track(&all, 2);
    assert_eq!(second.len(), 3);
    assert!(second[1].data == expected(1));
    assert!(second[2].data.iter().all(|&byte| byte == 0));
}

/// A tape can have recordings with different sample rates.
#[test]
fn sample_rate_changes() {
    let first = Dv::default();
    let second = Dv {
        rate: 2,
        samples: 1067,
        ..first
    };
    let data = [first.frame(1, sample), second.frame(2, sample)].concat();
    let mut reader = open(data);
    let rates = reader.tracks()[1..]
        .iter()
        .map(|track| track.audio().unwrap().sample_rate);
    assert_eq!(rates.collect::<Vec<_>>(), [48000, 32000]);
    let tracks: Vec<_> = packets(&mut reader)
        .iter()
        .map(|packet| packet.track)
        .collect();
    assert_eq!(tracks, [0, 1, 0, 2]);
}

#[test]
fn seeking() {
    let dv = Dv::default();
    let frames: Vec<_> = (0..12).map(|number| dv.frame(number, sample)).collect();
    let mut reader = open(frames.concat());
    let all = packets(&mut reader);
    for time in (-50..500).step_by(7).map(|time| time * 1_000_000) {
        for selected in [&[0, 1][..], &[0], &[1]] {
            reader.select(selected);
            reader.seek(time).unwrap();
            let rest = packets(&mut reader);
            let of_selected = all.iter().filter(|packet| selected.contains(&packet.track));
            let of_selected: Vec<_> = of_selected.collect();
            let is_before = |packet: &&&Packet| packet.time.unwrap() <= time.max(0);
            let best = of_selected.iter().rfind(is_before).unwrap().time;
            assert_eq!(rest[0].time, best, "{time}");
            assert!(of_selected.ends_with(&rest.iter().collect::<Vec<_>>()));
        }
    }
}

#[test]
fn damaged_files() {
    let dv = Dv::default();
    let mut frames: Vec<_> = (0..6).map(|number| dv.frame(number, sample)).collect();
    // One without a header stays at its place.
    frames[1][..480].fill(0xff);
    // Something else between two frames.
    frames[3].extend([7; 1000]);
    // The last one is cut off.
    frames[5].truncate(100_000);
    let mut reader = open([&[5; 700][..], &frames.concat()].concat());
    assert_eq!(reader.format(), Format::Dv);
    let all = packets(&mut reader);
    let video = of_track(&all, 0);
    let numbers: Vec<_> = video.iter().map(|packet| packet.data[1000]).collect();
    assert_eq!(numbers, [0, 1, 2, 3, 4]);
    let damaged: Vec<_> = video.iter().map(|packet| packet.is_damaged).collect();
    assert_eq!(damaged, [false, true, false, false, false]);
    assert_eq!(video[4].time, Some(133_466_667));
    assert_eq!(video[4].offset, 700 + 4 * 120_000 + 1000);
}

/// AVI can have the sound only in the video, or in a track of its own too.
#[test]
fn in_avi() {
    let dv = Dv {
        is_50: true,
        samples: 1920,
        ..Dv::default()
    };
    let frames: Vec<_> = (0..5).map(|number| dv.frame(number, sample)).collect();
    let write = |kind: &[u8; 4], has_own: bool| {
        let mut avi = Avi::default();
        match kind {
            b"iavs" => avi.stream(kind, [1, 25], 0, &[0xff; 32]),
            _ => avi.video(b"dvsd", &[]),
        }
        if has_own {
            avi.pcm();
        }
        for frame in &frames {
            avi.add(b"00dc", frame, true);
            if has_own {
                avi.add(b"01wb", &[1; 640], true);
            }
        }
        avi.write(AviIndex::Old)
    };
    // The handler of a stream with both is not set here, so this one has only video.
    let mut reader = open(write(b"vids", false));
    assert_eq!(reader.tracks().len(), 2);
    let info = reader.tracks()[0].video().unwrap();
    assert_eq!((info.width, info.height), (720, 576));
    assert_eq!(info.pixel_aspect, Some((16, 15)));
    let all = packets(&mut reader);
    let sounds = of_track(&all, 1);
    assert_eq!(sounds.len(), 5);
    assert!(
        sounds
            .iter()
            .all(|packet| packet.data == sound(0, 1920, sample))
    );
    assert_eq!(sounds[3].time, Some(120_000_000));

    for selected in [&[0, 1][..], &[1], &[0]] {
        reader.select(selected);
        reader.seek(130_000_000).unwrap();
        let rest = packets(&mut reader);
        let expected = all
            .iter()
            .filter(|packet| selected.contains(&packet.track) && packet.time >= Some(120_000_000));
        assert!(rest.iter().eq(expected), "{selected:?}");
    }
    // Choosing another track in the middle does not repeat anything.
    reader.select(&[1]);
    reader.seek(0).unwrap();
    assert_eq!(reader.next_packet().unwrap().unwrap().time, Some(0));
    reader.select(&[0, 1]);
    let next: Vec<_> = (0..2)
        .map(|_| reader.next_packet().unwrap().unwrap())
        .collect();
    assert_eq!([next[0].track, next[1].track], [0, 1]);
    assert_eq!(next[1].time, Some(40_000_000));

    let mut reader = open(write(b"vids", true));
    assert_eq!(reader.tracks().len(), 2);
    let all = packets(&mut reader);
    assert_eq!(reader.tracks()[1].audio().unwrap().sample_rate, 8000);
    assert!(of_track(&all, 1).iter().all(|packet| packet.data[0] == 1));
}
