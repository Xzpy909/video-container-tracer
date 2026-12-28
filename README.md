# video-container-tracer

Reads video containers, in safe Rust with no dependencies. It finds the video,
sound and subtitle tracks of a file and gives their contents to a decoder. It
does not decode anything itself, and it does not write files.

It is for the formats that [mkv-tracer](https://github.com/Xzpy909/mkv-tracer) and
[mp4-tracer](https://github.com/Xzpy909/mp4-tracer) do not read. So far these are
MPEG transport streams and AVI. It is written from the public specifications:
ISO/IEC 13818-1 (ITU-T H.222.0), ETSI EN 300 468, the AVI RIFF File Reference and
the OpenDML extensions, and those of the codecs.

## What works

### MPEG-TS and M2TS

| | |
|---|---|
| Files | MPEG-TS (`.ts`), also with error correction (204 and 208 bytes), and M2TS from Blu-ray discs and AVCHD cameras (`.m2ts`, `.mts`) |
| Video | H.264, HEVC, VVC, MPEG-1, MPEG-2, MPEG-4 Part 2, VC-1 |
| Sound | AAC (ADTS and LATM), MP1, MP2, MP3, AC-3, E-AC-3, DTS and DTS-HD, TrueHD, Opus, uncompressed audio of Blu-ray discs |
| Subtitles | PGS, DVB subtitles, teletext, with languages and pages |
| Other codecs | The contents as they are in the file, one PES packet at a time |
| Times | Presentation and decoding times from the start of the file, also when the clock of the file starts again from 0 |
| Seeking | To the last key packet before a time |
| Also | Several programs and their names, size and pixel aspect of video, channels and sample rate of sound, tracks that appear later |

A transport stream does not tell where pictures and frames of sound start and
end. This library finds out, so that each packet is one picture, or one frame of
sound. Two fields in H.264 or MPEG-2 make one picture.

Recordings often have damaged parts. Reading goes on after them, and packets that
lack something are marked with `Packet::is_damaged`.

What is left out:

- Encrypted parts, and Blu-ray discs that are still encrypted
- Chapters, titles and the order of files of a Blu-ray disc, which are in other
  files next to the `.m2ts` files
- Joined recordings where the times start again: the packets are all there, but
  their times jump, and the duration and seeking can be wrong
- Times after more than 23 hours

### AVI

| | |
|---|---|
| Files | `.avi` and `.divx`, also with several parts for more than 1 GB (OpenDML), without an index, or cut off |
| Video | MPEG-4 Part 2 (DivX, Xvid), DivX 3 and Microsoft's versions of MPEG-4, H.264, HEVC, WMV, MPEG-1, MPEG-2, Motion JPEG, DV, VP8, uncompressed, and others by their four letters |
| Sound | MP2, MP3, AC-3, DTS, AAC, uncompressed, and others by their number |
| Subtitles | XSUB of DivX files, with start and duration, and subtitle files inside the AVI file (SRT, SSA) |
| Times | Also with B-frames in MPEG-1, MPEG-2 and MPEG-4 Part 2, for which AVI does not tell them |
| Seeking | With the index, to the last key packet before a time |

Old DivX and Xvid files can have two pictures in a chunk. These become two packets,
and the empty picture that follows is left out.

What is left out:

- Presentation times of H.264, HEVC and VC-1 with B-frames. Packets that are not
  keys have only `decode_time` then, and the decoder has to put the pictures in
  order. Key packets have the time of their place in the file.
- Sound inside DV video, menus and chapters of DivX files, and changes of the
  palette in old files with 256 colors
- Languages of tracks, which are only in the name if at all

If the index is missing or damaged, opening goes through the whole file.

### Tests with real files

So far everything was tested with files made by FFmpeg or by hand, and not with
real discs, broadcasts or old AVI files. PGS, DTS-HD, AC-3 inside TrueHD, and the languages and
pages of DVB subtitles and teletext were only tested with small streams made by
hand. The same goes for subtitle files in AVI, H.264 that is stored as in MP4, and
damaged indexes. VVC, VC-1, WMV 9, MP1, DV and 3D video (MVC) were not tested at all.

## Use

```rust
use std::fs::File;
use video_container_tracer::{Reader, TrackKind};

let mut reader = Reader::open(File::open("clip.m2ts")?)?;
let mut tracks = reader.tracks().iter();
let video = tracks.position(|track| track.kind() == TrackKind::Video).unwrap();

reader.select(&[video]);
reader.seek(10_000_000_000)?;
while let Some(packet) = reader.next_packet()? {
    // `packet.data` is one picture, and `packet.time` is when to show it, in
    // nanoseconds. After a seek, the first ones can be earlier than that time.
}
```

`Format::detect` tells from the first 2 KB whether this library can read a file.

Unlike in MP4 and Matroska, H.264 and HEVC have start codes here, and the
parameter sets are in the packets, or for some AVI files in `Track::config`. For
[r264-tracer](https://github.com/Xzpy909/r264-tracer), divide them into NAL units:

```rust
decoder.set_timestamp(packet.time);
for unit in r264_tracer::nal::annex_b_units(&packet.data) {
    decoder.decode_nal(unit)?;
}
```

AAC has an ADTS header before each frame, which `AdtsReader` of
[aac-tracer](https://github.com/Xzpy909/aac-tracer) reads.

To see what is in a file:

```sh
cargo run --release --example packets -- clip.ts
```

## Plan

1. **MPEG-TS and M2TS** (done)
2. **AVI** (done) **and MPEG-PS:** `.mpg`, `.vob`, `.vro`, Video CD and raw MPEG
   video
3. **FLV and WMV:** also F4V and ASF
4. **Older web formats:** RealMedia, Ogg video
5. **Cameras and studios:** MXF, GXF, LXF, raw DV
6. **TV recordings:** WTV, DVR-MS, TiVo, Topfield, PVA
7. **Raw video:** NUT, Y4M
8. **Games and history:** Bink, Smacker, CRI, PSP, NSV, VIVO, FLIC, Amiga ANIM

`Reader`, `Track` and `Packet` are the same for all formats. What is special about
a format is in a folder of its own, such as `src/ts`. `src/frames` divides streams
into pictures and frames of sound, and `src/pes.rs` reads PES packets. MPEG-PS
needs both of these too. `src/windows.rs` has the headers and codec names of
Windows, which are also in WMV.

## Tests

`cargo test` needs nothing but Rust. The clips in `tests/data` were made with
`tests/data/generate.sh` from synthetic pictures and sound, and are compared with
what FFmpeg reads from them. `tests/structure.rs` builds streams by hand for what
FFmpeg does not write.

Larger tests run on request. This one makes 25 files with FFmpeg, with many codecs
and layouts, and 15 AVI files, and compares every packet. It also seeks in longer
files, and needs 2.5 GB for a large one:

```sh
cargo test --release --test ffmpeg_sweep -- --ignored
```

And this reads a million damaged files with overflow checks on:

```sh
cargo test --profile fuzz --test fuzz -- --ignored --nocapture
```

## License

Either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.
