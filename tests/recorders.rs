//! Reads recordings of TiVo, Topfield and PVA that are made by hand. The pictures and
//! the sound come from a clip that FFmpeg made.

mod common;

use std::fs;

use common::{ProgramStream, Pva, Stream, Ty, archive, mp2, open, packets, protected};
use video_container_tracer::{Codec, Format, Packet, TrackKind};

fn clip() -> Vec<Packet> {
    packets(&mut open(fs::read("tests/data/mpeg2.ts").unwrap()))
}

/// The time in units of 1/90000 seconds.
fn ticks(packet: &Packet) -> u64 {
    ((packet.time.unwrap() * 9 + 50_000) / 100_000) as u64
}

/// Compares with the clip. Times may be rounded.
fn check(found: &[Packet], expected: &[Packet]) {
    for track in 0..2 {
        let of_track = |packet: &&Packet| packet.track == track;
        let found: Vec<_> = found.iter().filter(of_track).collect();
        let expected: Vec<_> = expected.iter().filter(of_track).collect();
        assert_eq!(found.len(), expected.len(), "track {track}");
        let first = expected[0].time.unwrap() - found[0].time.unwrap();
        for (found, expected) in found.iter().zip(&expected) {
            assert!(found.data == expected.data);
            assert_eq!(found.is_key, expected.is_key);
            assert!(!found.is_damaged);
            let difference = expected.time.unwrap() - found.time.unwrap() - first;
            assert!(difference.abs() < 20_000, "{difference}");
        }
    }
}

/// Seeks to many times, and compares with all packets.
fn check_seeking(data: &[u8], end: i64) {
    let mut reader = open(data.to_vec());
    let all = packets(&mut reader);
    for time in (-1..end / 37_000_000 + 2).map(|time| time * 37_000_000) {
        reader.seek(time).unwrap();
        let rest = packets(&mut reader);
        let mut keys = all.iter().filter(|p| p.track == 0 && p.is_key);
        let first = keys.clone().next().unwrap();
        let best = keys.rfind(|key| key.time.unwrap() <= time);
        let of_track = |packets: &[Packet], track| {
            let packets = packets.iter().filter(|packet| packet.track == track);
            packets.cloned().collect::<Vec<_>>()
        };
        assert!(of_track(&rest, 0)[0] == *best.unwrap_or(first), "{time}");
        for track in 0..2 {
            assert!(of_track(&all, track).ends_with(&of_track(&rest, track)));
        }
    }
}

fn pva(start: u64) -> Pva {
    let mut pva = Pva::default();
    for packet in clip() {
        let time = (start + ticks(&packet)) % (1 << 33);
        match packet.track {
            0 => pva.video(time, &packet.data, 500),
            _ => pva.sound(0xc0, time, &packet.data, 60),
        }
    }
    pva
}

#[test]
fn pva_with_mpeg2() {
    // Video has only 32 bits of its time, which start again in the second one. In the
    // last one, all 33 bits do.
    for start in [
        1000,
        (1 << 32) - 90_000,
        (1 << 32) + 1000,
        (1 << 33) - 90_000,
    ] {
        let data = pva(start).data;
        assert_eq!(Format::detect(&data[..2048]), Some(Format::Pva));
        let mut reader = open(data.clone());
        assert_eq!(reader.format(), Format::Pva);
        let codecs: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
        assert_eq!(codecs, [Codec::Mpeg2Video, Codec::Mp3]);
        assert_eq!(reader.tracks()[0].video().unwrap().width, 64);
        let duration = reader.duration().unwrap();
        assert!((duration - 2_020_000_000).abs() < 40_000_000, "{duration}");
        check(&packets(&mut reader), &clip());
        check_seeking(&data, duration);
    }
}

#[test]
fn pva_with_another_clock_in_the_middle() {
    for second in [500_000_000, 200_000] {
        let mut pva = pva(90_000_000);
        for packet in clip() {
            let time = second + ticks(&packet);
            match packet.track {
                0 => pva.video(time, &packet.data, 6000),
                _ => pva.sound(0xc0, time, &packet.data, 2000),
            }
        }
        let mut reader = open(pva.data);
        let duration = reader.duration().unwrap();
        assert!((duration - 4_020_000_000).abs() < 80_000_000, "{duration}");
        let all = packets(&mut reader);
        let count = clip().len();
        assert_eq!(all.len(), 2 * count);
        let latest = all.iter().map(|packet| packet.time.unwrap()).max();
        assert!(latest.unwrap() < duration);
    }
}

#[test]
fn damaged_pva() {
    let whole = packets(&mut open(pva(1000).data));
    let mut data = pva(1000).data;
    let pictures = || whole.iter().filter(|packet| packet.track == 0);
    let place = pictures().nth(20).unwrap().offset as usize;
    // Takes away the end of one packet and the start of the next.
    data.drain(place + 100..place + 520);
    let found = packets(&mut open(data));
    let same = pictures().filter(|packet| {
        found
            .iter()
            .any(|found| (found.time, &found.data) == (packet.time, &packet.data))
    });
    assert!(same.count() >= pictures().count() - 2);
    assert!(found.iter().any(|packet| packet.is_damaged));
}

/// Characters with an odd number of bits.
fn pair(text: &[u8; 2]) -> [u8; 2] {
    text.map(|byte| byte | ((byte.count_ones() as u8 + 1) & 1) << 7)
}

/// A recording with captions before each picture.
fn ty(start: u64) -> Ty {
    let mut ty = Ty::default();
    for (index, packet) in clip().into_iter().enumerate() {
        let time = start + ticks(&packet);
        if packet.track == 1 {
            ty.sound(3, 0xc0, time, &packet.data);
            continue;
        }
        ty.captions(1, pair(b"\0\0"));
        ty.captions(2, pair(b"Hi"));
        ty.video(time, &packet.data);
        if index % 40 == 39 {
            ty.end_chunk();
        }
    }
    ty.end_chunk();
    ty
}

#[test]
fn tivo() {
    let mut whole = Ty::default();
    whole.master();
    whole.data.extend(ty(90_000).data);
    let without_master = ty(90_000).data;
    let (first, second) = without_master.split_at(Ty::CHUNK);
    let archive = archive(&[
        ("showing.xml", b"<showing>Moonforge</showing>"),
        ("part00.ty", first),
        ("part01.ty", second),
    ]);
    for data in [&whole.data, &without_master, &archive] {
        assert_eq!(Format::detect(&data[..2048]), Some(Format::Tivo));
        let mut reader = open(data.clone());
        assert_eq!(reader.format(), Format::Tivo);
        let codecs: Vec<_> = reader.tracks().iter().map(|track| track.codec()).collect();
        // There is nothing in the first field.
        assert_eq!(codecs, [Codec::Mpeg2Video, Codec::Mp3, Codec::Cea608]);
        let captions = &reader.tracks()[2];
        assert_eq!((captions.kind(), captions.id()), (TrackKind::Subtitle, 2));
        let duration = reader.duration().unwrap();
        assert!((duration - 2_020_000_000).abs() < 40_000_000, "{duration}");
        let all = packets(&mut reader);
        check(&all, &clip());
        check_seeking(data, duration);

        let captions: Vec<_> = all.iter().filter(|packet| packet.track == 2).collect();
        assert_eq!(captions.len(), 50);
        assert!(captions.iter().all(|packet| packet.data == pair(b"Hi")));
        // They are in the order in which pictures are shown.
        let times = captions.iter().map(|packet| packet.time.unwrap());
        assert!(times.is_sorted());
        // Each packet is where its record is described.
        for packet in all.iter().filter(|packet| packet.track == 1) {
            assert_eq!(data[packet.offset as usize + 3], 0xc0);
        }
    }
}

/// The headers of the sound can be divided, also between two chunks.
#[test]
fn divided_headers() {
    for (cut, is_new_chunk) in [(4, false), (8, false), (8, true), (13, true)] {
        let mut ty = Ty::default();
        let picture = clip()
            .into_iter()
            .find(|packet| packet.is_key && packet.track == 0);
        ty.video(90_000, &picture.unwrap().data);
        let mut rest = Vec::new();
        for number in 0..20u8 {
            let time = 90_000 + u64::from(number) * 2160;
            let mut pes = common::pes(Some(time), &mp2(number));
            pes[3] = 0xc0;
            // The first part has the end of the frame before.
            let start = [&rest[..], &pes[..cut]].concat();
            rest = pes[pes.len() - 1..].to_vec();
            ty.record(3, 0xc0, &start);
            if is_new_chunk {
                ty.end_chunk();
            }
            ty.record(2, 0xc0, &pes[cut..pes.len() - 1]);
        }
        ty.record(2, 0xc0, &rest);
        ty.end_chunk();
        let mut master = Ty::default();
        master.master();
        master.data.extend(ty.data);
        let found = packets(&mut open(master.data));
        let sound: Vec<_> = found.iter().filter(|packet| packet.track == 1).collect();
        assert_eq!(sound.len(), 20, "{cut}");
        for (number, packet) in sound.into_iter().enumerate() {
            assert_eq!(packet.data, mp2(number as u8), "{cut}");
            assert_eq!(packet.time, Some(number as i64 * 24_000_000), "{cut}");
        }
    }
}

/// A frame of AC-3 with 128 kbit/s, which lasts 32 ms.
fn ac3(content: u8) -> Vec<u8> {
    let mut frame = vec![content; 512];
    frame[..7].copy_from_slice(&[0x0b, 0x77, 0, 0, 16, 0x40, 0x40]);
    frame
}

/// Older recorders for satellite have AC-3 with two bytes after each frame, and put a part
/// of it into another record.
#[test]
fn tivo_with_ac3() {
    let mut ty = Ty::default();
    ty.master();
    let picture = clip()
        .into_iter()
        .find(|packet| packet.is_key && packet.track == 0);
    ty.video(90_000, &picture.unwrap().data);
    for number in 0..20 {
        let time = 90_000 + u64::from(number) * 2880;
        let frame = ac3(number + 1);
        ty.sound(9, 0xbd, time, &frame[..300]);
        ty.record(2, 0xc0, &[&frame[300..], &[0, 0]].concat());
    }
    ty.end_chunk();
    let mut reader = open(ty.data);
    assert_eq!(reader.tracks()[1].codec(), Codec::Ac3);
    let found = packets(&mut reader);
    let sound: Vec<_> = found.iter().filter(|packet| packet.track == 1).collect();
    assert_eq!(sound.len(), 20);
    for (number, packet) in sound.into_iter().enumerate() {
        assert_eq!(packet.data, ac3(number as u8 + 1));
        assert_eq!(packet.time, Some(number as i64 * 32_000_000));
    }
}

#[test]
fn encrypted_tivo() {
    let mut program = ProgramStream::default();
    for packet in clip() {
        let time = 90_000 + ticks(&packet);
        program.pack(time);
        // Pack headers can have bytes without a meaning at their end.
        *program.data.last_mut().unwrap() = 0xfa;
        program.data.extend([0xff; 2]);
        let start = program.data.len();
        let id = [0xe0, 0xc0][packet.track];
        program.packet(id, Some(time), &packet.data);
        // Some packets are clear.
        if time > 100_000 && !packet.is_key {
            program.data[start + 6] |= 0x30;
        }
    }
    let transport = fs::read("tests/data/mpeg2.ts").unwrap();
    for (is_transport_stream, stream) in [(false, &program.data), (true, &transport)] {
        let data = protected(is_transport_stream, stream);
        assert_eq!(Format::detect(&data[..2048]), Some(Format::Tivo));
        let mut reader = open(data);
        assert_eq!(reader.format(), Format::Tivo);
        assert_eq!(reader.tracks().len(), 2);
        assert_eq!(reader.tracks()[0].video().unwrap().width, 64);
        assert!(reader.tracks().iter().all(|track| track.is_encrypted()));
        assert!(reader.next_packet().unwrap().is_none());
        reader.seek(1_000_000_000).unwrap();
        assert!(reader.next_packet().unwrap().is_none());
    }
}

/// The list has all programs of the channel, but only one of them is recorded.
#[test]
fn topfield() {
    let mut stream = Stream::default();
    stream.add(0, &common::pat(&[(7, 0x70), (8, 0x80), (9, 0x90)]));
    stream.add(0x80, &common::pmt(8, &[(3, 0x81, &[])]));
    for number in 0..20u8 {
        let mut pes = common::pes(Some(90_000 + u64::from(number) * 2160), &mp2(number));
        pes[3] = 0xc0;
        stream.add(0x81, &pes);
    }
    let mut data = b"TFrc\x50\x10".to_vec();
    data.resize(3760, 0);
    data[18..20].copy_from_slice(&8u16.to_be_bytes());
    data.extend(&stream.data);
    assert_eq!(Format::detect(&data[..6000]), Some(Format::MpegTs));
    let mut reader = open(data.clone());
    let numbers = |reader: &common::File| {
        let programs = reader.programs().iter();
        programs.map(|program| program.number).collect::<Vec<_>>()
    };
    assert_eq!(numbers(&reader), [8]);
    let found = packets(&mut reader);
    assert_eq!(found.len(), 20);
    assert_eq!(found[3].data, mp2(3));
    assert_eq!(found[0].offset, 3760 + 2 * 188);
    // If the header is about something else, all of them stay.
    data[19] = 77;
    assert_eq!(numbers(&open(data)), [7, 8, 9]);
}
