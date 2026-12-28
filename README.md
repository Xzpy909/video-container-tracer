# video-container-tracer

Reads video containers, in safe Rust with no dependencies. It finds the video,
sound and subtitle tracks of a file and gives their contents to a decoder. It
does not decode anything itself, and it does not write files.

It is for the formats that [mkv-tracer](https://github.com/Xzpy909/mkv-tracer) and
[mp4-tracer](https://github.com/Xzpy909/mp4-tracer) do not read. These are
the MPEG family (transport streams, program streams, Video CDs and raw video),
AVI, FLV, ASF (WMV and WMA), RealMedia, Ogg (OGV and OGM), raw DV, GXF, LXF,
MXF, recordings of Windows Media Center (WTV and DVR-MS), TiVo, Topfield and PVA,
animations of games and early computers (Bink, Smacker, FLIC and Amiga ANIM), other videos
of games (PMF of the PSP and USM of CRI), early web video (NSV and VIVO), and NUT and Y4M
of FFmpeg and other free programs.
It is written from the public specifications: ISO/IEC 11172-1 and 13818-1
(ITU-T H.222.0), ETSI EN 300 468, the
AVI RIFF File Reference and the OpenDML extensions, Adobe's specification of FLV,
Enhanced RTMP, the Advanced Systems Format Specification, the RealMedia File Format,
RFC 3533 for Ogg, IEC 61834 and SMPTE ST 314 and ST 370 for DV, SMPTE ST 360 and
RDD 14 for GXF, SMPTE ST 377-1 and those that go with it for MXF, the NUT Open Container
Format, and those of the codecs. RealVideo and RealAudio have none that is
public. What is needed of them here is known from FFmpeg and others who worked it out.
OGM and LXF never had one either, so these parts follow real files, and those of
ogmtools or what FFmpeg knows. The same goes for TiVo, PVA, WTV, Bink, Smacker, PMF,
USM, NSV, VIVO and Y4M, and for what DVR-MS adds to ASF and FFmpeg to NUT.

## What works

### MPEG-TS and M2TS

| | |
|---|---|
| Files | MPEG-TS (`.ts`), also with error correction (204 and 208 bytes), M2TS from Blu-ray discs and AVCHD cameras (`.m2ts`, `.mts`), and recordings of Topfield (`.rec`) |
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

Topfield's recorders put a header before the stream. It tells which program was recorded,
so `Reader::programs` leaves out the others of the same channel, of which there is nothing
in the file.

What is left out:

- The title, description and date in the header of Topfield
- Encrypted parts, and Blu-ray discs that are still encrypted
- Chapters, titles and the order of files of a Blu-ray disc, which are in other
  files next to the `.m2ts` files
- Joined recordings where the times start again: the packets are all there, but
  their times jump, and the duration and seeking can be wrong
- Times after more than 23 hours

### MPEG-PS, DVD, Video CD and raw MPEG video

| | |
|---|---|
| Files | MPEG-PS of MPEG-1 and MPEG-2 (`.mpg`, `.vob`), DVD recorders (`.vro`), Video CD and Super Video CD with or without the sectors of the CD (`.dat`, `.mpg`), MPEG-1 and MPEG-2 video without a container (`.m2v`, `.m1v`) |
| Video | MPEG-1, MPEG-2, H.264, HEVC, MPEG-4 Part 2, VC-1 |
| Sound | MP1, MP2, MP3, AAC, AC-3, DTS, uncompressed audio of DVDs |
| Subtitles | DVD, Super Video CD (OGT), China Video Disc (CVD), teletext, DVB subtitles. The parts of a subtitle are joined |
| Times | Of every MPEG-1 and MPEG-2 picture, also where the file has none, and for movies on NTSC discs, whose pictures last for 2 or 3 fields in turn |
| Joined recordings | DVDs and files of DVD recorders often start again from 0 in the middle. The times here go on, and duration and seeking include all parts |

These files rarely tell what is in them, so the codecs are found out from the
contents.

What is left out:

- What is in the `.IFO` files of a DVD: titles, chapters, angles, and the languages
  of tracks and colors of subtitles. Each `.VOB` file is opened on its own.
- Encrypted parts of DVDs
- SDDS sound, and the files of DVD-Audio and HD DVD (`.aob`, `.evo`)
- In files of more than 16 MB, a short recording between two others can be missed
  when opening. It is found when reading gets there, and the times after it and the
  duration change then.
- For video without a container of more than 32 MB, the duration is an estimate.
  The first seek reads everything before that place.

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
- Menus and chapters of DivX files, and changes of the
  palette in old files with 256 colors
- Languages of tracks, which are only in the name if at all

DV can have the sound inside its video. If there is no other sound, or if the file
says that both are together (type 1), this sound becomes tracks of its own.

If the index is missing or damaged, opening goes through the whole file.

### FLV

| | |
|---|---|
| Files | `.flv`, also from recorders of streams, cut off, or with a wrong header |
| Video | Sorenson H.263, Screen Video 1 and 2, VP6 with and without transparency, H.264, and HEVC, VVC, AV1, VP8, VP9 of Enhanced RTMP. Also HEVC in the way that was common before that |
| Sound | MP3, AAC, Nellymoser, Speex, ADPCM, A-law, µ-law, uncompressed, and Opus, FLAC, AC-3, E-AC-3 of Enhanced RTMP |
| Subtitles | Text (`onTextData`) |
| Times | Presentation and decoding times. The first one counts as 0, also in recordings that start in the middle of a stream |
| Seeking | To the last key packet before a time, without an index |
| Also | Several tracks of Enhanced RTMP. If the parameter sets of H.264 or HEVC change, the first packet after that has the new ones |

If the configuration of the sound changes in the middle, what follows is another
track.

What is left out:

- Encrypted tracks, which are only listed
- Titles and other metadata, cue points, and captions other than `onTextData`
- Joined files where the times start again: the packets are all there, but their
  times jump, and the duration and seeking can be wrong
- After seeking over a change of the configuration that was not read yet, the
  packets have the ones from the start of the file, until the next change

**F4V** has a similar name, but is MP4. [mp4-tracer](https://github.com/Xzpy909/mp4-tracer)
reads it. Files that are named `.f4v` but contain FLV work here.

### ASF, WMV and WMA

| | |
|---|---|
| Files | `.wmv`, `.wma` and `.asf`, also recordings of streams, cut off, or with damaged parts |
| Video | WMV 7, 8 and 9, VC-1, Microsoft's versions of MPEG-4, MPEG-4 Part 2, H.264, MPEG-2, Motion JPEG, and others by their four letters, such as those for screen recordings |
| Sound | WMA 1, 2, Professional, Lossless and Voice, MP2, MP3, AAC, AC-3, uncompressed, and others by their number |
| Times | Also with B-frames, where most programs write only when a picture is decoded |
| Seeking | To the last key packet before a time, with or without an index |
| Also | Languages and names of tracks, the shape of the pixels, and sound that was mixed up against losses |

What is left out:

- Files with DRM. Their tracks are listed as encrypted and have no packets.
- Titles, cover art and other metadata, and markers (chapters)
- Presentation times of H.264 with B-frames if the file has only the times of
  decoding, as with FFmpeg. It is the same as in AVI then.
- Which video tracks show the same with different bit rates. All of them are
  listed.

Recordings of Windows Media Center (`.dvr-ms`) are ASF too, but have extensions of their
own. They are a format of their own here, which is described below.

### RealMedia

| | |
|---|---|
| Files | `.rm`, `.rmvb`, `.rv` and `.ra`, also recordings of streams, cut off, or with damaged parts |
| Video | RealVideo 1 (5), G2, 8, 9 and 10. Each packet is one picture with all of its slices |
| Sound | RealAudio 1, 2 and G2 to 10 (14.4, 28.8, Cook), Sipro, ATRAC3, AAC, AC-3, RealAudio Lossless. The frames are back in their right order, one in each packet |
| Times | Also with B-frames, whose correct times are only in the pictures. The first time counts as 0 |
| Seeking | To the last key picture before a time, without the index, which many files lack |
| Also | Files with several bit rates (SureStream), and those where the bit rate changes in the middle. Each version is a track |

Some files are wrong about which pictures are keys, so this is read from the pictures.

What is left out:

- Files with DRM
- Recordings of RealPlayer and RealDownload (`.ivr`), and streams in the packets of
  RTP
- Titles and other metadata. Links, image maps and other events are tracks of the
  kind `Other`, with their contents as they are.
- `decode_time`, because the files do not have it. The packets are in the order of
  decoding.
- Which video tracks show the same with different bit rates. All of them are
  listed.

### Ogg and OGM

| | |
|---|---|
| Files | `.ogv`, `.ogg`, `.oga`, `.opus`, `.spx` and `.ogm`, also cut off, with damaged parts, or several files joined to one |
| Video | Theora, VP8, Dirac. In OGM, MPEG-4 Part 2 (DivX, Xvid), DivX 3, and others by their four letters |
| Sound | Vorbis, Opus, FLAC, Speex. In OGM also MP2, MP3, AC-3, DTS, AAC, uncompressed, and others by their number |
| Subtitles | Kate, and the text of OGM, with start and duration |
| Times | Also with B-frames in OGM, and which samples at the start and end are not for listening |
| Seeking | To the last key packet before a time, without an index |
| Also | Languages and names of tracks, from the comments or the Skeleton. In joined files, the times go on, and tracks with the same settings stay the same track |

What is left out:

- Titles, artists and other metadata, cover art, and chapters
- The order and the start that a Skeleton can give for showing parts of a file, and
  its index
- Theora from before version 3.2 (2004), CELT, and OggPCM, which are only listed
- What repeats a Kate subtitle for players that start in the middle
- OGM does not tell which encoding its text has. The bytes are as in the file.
- In large files, a short one between two others can be missed when opening. It is
  found when reading gets there, and the times after it and the duration change then.

### DV

| | |
|---|---|
| Files | `.dv` and `.dif` without a container, as copied from a camera, also cut off, with damaged parts, or with something else between frames |
| Video | DV, DVCAM and DVCPRO, DVCPRO 50 and DVCPRO HD, in the systems with 25, 29.97, 50 and 59.94 frames per second. The shape of the pixels tells 4:3 from 16:9 |
| Sound | The sound inside the frames, as uncompressed stereo tracks with 48000, 44100 or 32000 Hz |
| Times | From the place in the file, because all frames have the same size |
| Seeking | To any frame |

The packets with video are whole frames, so they have the sound too. Decoders ignore
it. Sound with 12 bits comes out with 16. Many cameras leave space for a second
track with sound, which is only listed if it is not silent. If the sample rate
changes in the middle, what follows is another track.

What is left out:

- The dates of the recording, time codes, and where a new scene starts
- Hiding errors of the tape. Samples that the camera marked as wrong are silent.
- A file that changes between systems: the times are only right for the first one
- Sound of DVCPRO HD with 720 lines was only compared with the specification,
  because FFmpeg reads it differently

### GXF and LXF

| | |
|---|---|
| Files | `.gxf` and `.lxf` of servers for television, also cut off or with damaged parts |
| Video | GXF: MPEG-1, MPEG-2, DV, H.264, Motion JPEG. LXF: MPEG-1, MPEG-2, DV, Motion JPEG |
| Sound | Uncompressed, with 16 to 32 bits. In GXF each channel is a track. In LXF one track has all of them |
| Times | Also with B-frames. The first picture or sample counts as 0 |
| Seeking | To the last key picture before a time, without an index |

Sound with 20 bits comes out with 24.

What is left out:

- Titles, marks and time codes. Tracks with time codes are of the kind `Other`.
- AC-3 in GXF, which is divided between two tracks, and DNxHD. These tracks are only
  listed, with the contents as they are. The same goes for pictures without
  compression in LXF.
- Motion JPEG of old GXF servers has a header that common decoders do not know. Its
  tracks have the codec `Other`.
- Sound inside of DV in these files, because it is in tracks of its own as well

### MXF

| | |
|---|---|
| Files | `.mxf` of cameras (XDCAM, P2, XAVC and others), of editing programs (OP1a, and OPAtom with one track in each file), of broadcasters (also D-10, which is IMX) and of digital cinema (DCP, IMF), also cut off or with damaged parts |
| Video | MPEG-2, H.264 with AVC-Intra and XAVC, DV, DNxHD and DNxHR, ProRes, JPEG 2000, MPEG-4 Part 2, FFV1, VC-1, HEVC, CineForm, Canopus HQ, uncompressed |
| Sound | Uncompressed with 16 to 32 bits, also from the AES3 frames of D-10, A-law, MP2, AC-3, AAC |
| Subtitles | The subtitle files of digital cinema (TTML), whole |
| Other tracks | Ancillary data and VBI, as they are in the file. Captions are inside these |
| Layouts | Pictures and sound in turn for each picture, or each track in one piece. The index tells where pictures are, or else this library finds them |
| Times | Also with B-frames. 0 is where the program starts, and pictures from before that have a negative time |
| Seeking | To the last key picture before a time. Without an index, this reads through the file once |
| Also | Names and languages of tracks, the shape of the pixels, and `Track::label` for codecs that are not in this list |

AVC-Intra often comes without its parameter sets, which decoders need. They are always
the same for each size, so they are in `Track::config` then.

What is left out:

- Encrypted tracks of digital cinema. They are listed, but have no packets.
- Contents in other files. In OPAtom, DCP and IMF, each file has only one track, and
  what belongs together is in other files, such as AAF or XML.
- Edits. If a program has several parts one after the other (OP3), the contents are read
  in the order in which they are stored.
- Titles, marks, descriptions and time codes
- Fonts and pictures of subtitles, and captions that are inside of ancillary data
- Which channel of sound is which, and Dolby E, which looks like uncompressed sound
- Sound inside of DV, because it is in tracks of its own as well
- RAW and X-OCN of Sony, uncompressed DNxHR, and other rare codecs. These tracks have the
  codec `Other`, with the pictures as they are.
- Presentation times of H.264 and HEVC with B-frames if the index does not have them, as
  in files of FFmpeg

### WTV and DVR-MS

| | |
|---|---|
| Files | `.wtv` and `.dvr-ms`, the recordings of Windows Media Center, also cut off or with damaged parts |
| Video | MPEG-2, H.264, MPEG-1, and others by their four letters |
| Sound | MP2, AC-3, E-AC-3, AAC (ADTS and LATM), and others by their number |
| Subtitles | DVB subtitles and teletext with languages and pages, captions of North America (CEA-608 and CEA-708). The parts of a DVB subtitle are joined |
| Times | Of each picture, sound and subtitle, from the first picture or sound on |
| Seeking | To the last key picture before a time, without an index |
| Also | Which sound is for users with visual or hearing impairments |

The files often say something wrong about the codecs, such as MPEG-2 for H.264, so these
are found out from the contents.

Windows stores teletext as whole pages. They are put back into the form of a broadcast,
so that they are the same as from MPEG-TS. Captions of CEA-608 and CEA-708 are in one
stream in the file, and become two tracks with the same `Track::id`. Many programs have
their captions only inside the video, where they stay.

What is left out:

- Recordings with copy protection. Their tracks are listed as encrypted and have no
  packets. If a file only says that it is protected but can be read, it is read.
- Titles, descriptions, channels, cover art and other metadata
- `decode_time`, because the files do not have it. The packets are in the order of
  decoding.
- The tables of the broadcast in WTV, which are tracks of the kind `Other`
- If the type of a stream changes in the middle, what follows is another track. After
  seeking over a change that was not read yet, it is not noticed until the next one.

### TiVo

| | |
|---|---|
| Files | `.ty` and `.ty+` from the recorder itself, also without the chunk that describes the recording, and `.tmf`, which is an archive of these. `.TiVo` files that were copied to a computer are encrypted |
| Video | MPEG-2 |
| Sound | MP2, AC-3 |
| Subtitles | The captions of both fields (CEA-608), as pairs of bytes with their time. The second field also has the names of programs (XDS) |
| Times | Of every picture. If the clock starts again in the middle, the times here go on |
| Seeking | To the last key picture before a time, without an index |

Captions are stored in the order in which they are shown, unlike the pictures, and have no
time of their own. Each gets the time of the picture that is shown at that point, which
can be wrong by one picture, or by a few where the recorder wrote several at once.

`.TiVo` files need the key of the owner. Their tracks are listed as encrypted, with what
is known about them, and have no packets.

What is left out:

- Titles and descriptions, and data for the recorder
- Captions that are inside of the video, which is also the case for other formats

### PVA

| | |
|---|---|
| Files | `.pva` of TechnoTrend's cards and programs for digital television, also cut off or with damaged parts |
| Video | MPEG-2 |
| Sound | MP2, AC-3 |
| Times | Of every picture. Video has only a part of its time, which is completed with that of the sound. If the clock starts again in the middle, the times here go on |
| Seeking | To the last key picture before a time, without an index. Sound starts at the next place that has a time |

PVA has no subtitles or teletext.

### Bink and Smacker

| | |
|---|---|
| Files | `.bik` of versions 1.x, also inside of SMUSH, and `.smk`, also cut off |
| Video | Bink and Smacker, with what their decoders need from the header. The palette of Smacker is complete in each packet |
| Sound | Bink audio (DCT and RDFT), Smacker audio, uncompressed. All tracks, such as those for several languages |
| Times | Of every picture, and of sound by counting its samples |
| Seeking | To the last key picture before a time. In most files, only the first picture is a key |

The sound is often up to a second earlier in the file than its pictures. After seeking,
reading starts early enough for it.

What is left out:

- Bink 2 (`.bk2`), and files with Bink audio only (`.binka`)
- The last picture of some Smacker files, which leads back to the start for repeating

### FLIC and ANIM

| | |
|---|---|
| Files | `.fli`, `.flc` and `.flx`, also with the short header of some games, and `.anim` of the Amiga. Both also cut off or with damaged parts |
| Video | FLIC with 256 or more colors. ANIM with all its kinds of changes, as they are in the file |
| Sound | Uncompressed. In ANIM, both channels are put in turn |
| Times | Of every picture |
| Seeking | To the last whole picture before a time, which in most files is the first one |

What is left out:

- The pictures at the end that lead back to the start for repeating, if the file tells
  that there are some
- Some ANIM files have a list with the order of the pictures (`ANSQ`), so that parts
  repeat or go backwards. Packets are in the order of the file, with the times from there.
  The list is in `Track::config`.
- Sound in ANIM that is compressed
- If the file does not tell how long a picture lasts, this is a guess: 1/14 seconds in
  FLIC, and 1/15 in ANIM

### PMF of the PSP

| | |
|---|---|
| Files | `.pmf`, the videos of games and menus on Sony's PSP |
| Video | H.264 |
| Sound | ATRAC3+, in several tracks if there are any |
| Times | Of every picture, also where the file has none |
| Seeking | To the last key picture before a time |

Packets with sound keep the 8 bytes that come before each frame in these files, because
they tell the size, channels and sample rate. Most decoders need the frame without them.

What is left out:

- Subtitles and other streams of UMD discs (`.mps`), which are tracks of the kind `Other`
- The index and the parts for menus in the header

### USM of CRI

| | |
|---|---|
| Files | `.usm`, the videos in many games, also cut off or with damaged parts |
| Video | MPEG-1, H.264, VP9. A second video that tells how transparent the first one is becomes a track of its own |
| Sound | ADX and HCA, in all tracks. The header is in `Track::config` |
| Subtitles | Text in all languages, with start and duration |
| Times | Also with B-frames in MPEG-1 |
| Seeking | To the last key picture before a time |

The file has only a number for the language of subtitles. It is the last part of
`Track::id`, which is `0x300` for the first one.

Many games encrypt their videos, and most of these files do not say so. It shows in the
contents. Video and sound are listed as encrypted then and have no packets, but the
subtitles do, because they are never encrypted.

What is left out:

- Decryption
- An encrypted file that has only VP9, without sound or with HCA that does not tell, is not
  recognized
- Presentation times of H.264 with B-frames, as in AVI
- Cue points

### NSV

| | |
|---|---|
| Files | `.nsv` of Nullsoft, also recordings that start in the middle of a stream, cut off, or with damaged parts |
| Video | VP3, VP5, VP6, MPEG-4 Part 2, H.264, uncompressed |
| Sound | MP3, AAC, Speex, uncompressed |
| Subtitles | Text, with language, start and duration |
| Times | From counting pictures, because the file has none. The time of sound can be wrong by a few hundredths of a second |
| Seeking | To the last key picture before a time. The first time, this reads the file up to there |

What is left out:

- Titles, and data other than subtitles
- The position and color of subtitles

### VIVO

| | |
|---|---|
| Files | `.viv` of versions 1 and 2, also cut off or with damaged parts |
| Video | H.263 in version 1, and Vivo's own kind of it in version 2 |
| Sound | G.723.1 and Siren |
| Times | Of every picture. The files have only the lower bits of them |
| Seeking | To the last key picture before a time. In most files, only the first picture is a key |

What is left out:

- Titles and authors

### NUT

| | |
|---|---|
| Files | `.nut` of FFmpeg and MPlayer, in versions 3 and 4, also without syncpoints (for pipes), without an index, cut off, or with damaged parts |
| Video | H.264, HEVC, AV1, VP8, VP9, MPEG-1, MPEG-2, MPEG-4 Part 2, Theora, FFV1, Motion JPEG, JPEG 2000, uncompressed, and others by their four letters |
| Sound | AAC, MP2, MP3, AC-3, E-AC-3, DTS, Opus, Vorbis, FLAC, A-law, uncompressed, and others by their number or four letters |
| Subtitles | SSA and ASS, text, DVB subtitles |
| Times | Of every packet, from the first picture or sound on |
| Seeking | To the last key packet before a time, without the index |
| Also | Languages and names of tracks, the shape of the pixels, and which samples at the start and end are not for listening |

If a file has no syncpoints, opening goes through the whole file.

What is left out:

- Files of drafts from before version 3
- `decode_time`, because the files do not have it. The packets are in the order of
  decoding.
- Titles and other metadata, and chapters
- When a subtitle ends
- Palettes and new configurations that FFmpeg can store next to a frame
- The size of blocks of WMA and ADPCM, which NUT does not have. Decoders of these need it.

### Y4M

| | |
|---|---|
| Files | `.y4m`, also cut off, with damaged parts, or with parameters for single pictures |
| Video | Uncompressed, in all layouts that FFmpeg writes: 4:2:0, 4:1:1, 4:2:2, 4:4:4 also with transparency, and gray, with 8 to 16 bits |
| Times | From the number of the picture and the rate in the header. Without a rate, it is 25 pictures per second |
| Seeking | To any picture |

`Track::fourcc` tells the layout, and `Track::config` is the first line of the file, with
all details. If the pictures are not at equal distances, opening goes through the whole file.

What is left out:

- The parameters of single pictures, such as which field comes first
- If another file with another size or layout follows in the same file, only the first
  one is read correctly

### Tests with real files

PMF was tried with 8 public files, USM with 2, NSV with 33 and VIVO with 56. Pictures and
sound are the same as in FFmpeg, except for a zero that belongs to the next picture in a
few places of PMF, and around damaged parts, where this library finds more. FFmpeg does not
know the sound in PMF, but could decode what this library finds. The times of PMF and USM
are the same too. In many files of NSV and VIVO, FFmpeg counts too little or too much time
for some pictures. The times here fit the durations that the files tell. Seeking finds the
right places. No USM with subtitles, H.264, VP9, HCA or encryption was found, so
these were only tested with files made by hand, and with encrypted copies of the two real
ones.

NUT was tried with 5 public files and Y4M with 3. No others were found. In two NUT files and
two Y4M files, the contents and times of all 5,200 packets are the same as in FFmpeg, and
seeking finds the right places. FFmpeg does not finish reading a third NUT file, so its
only picture was not compared, and the third Y4M file has only the start of a picture. The
last two NUT files are drafts, which are not supported. The other codecs and layouts were
compared with files made by FFmpeg, and damaged parts were tested with files made by hand.

Bink was tried with 44 public files, Smacker with 8, FLIC with 21, and ANIM with 53, of
which 15 have sound. The packets are the same as in FFmpeg, except where that stops early or
leaves out something: all but the first of 997 pictures in a FLIC file, what follows a
damaged part in another, and all sound in ANIM. The times are the same too, except where the
file has none, and in ANIM files whose first picture has no time or where FFmpeg does not
find it. The sound in ANIM lasts as long as its pictures. Seeking finds the right places. Sound
in FLIC, version `k` of Bink, and uncompressed sound in Smacker were only tested
with files made by hand.

WTV was tried with 14 public files and DVR-MS with 20, up to 1 GB large. The contents of
all 526,000 packets of sound and video are the same as in FFmpeg, except that FFmpeg divides
some pictures of H.264 with two fields, and leaves out some zeros between pictures. The
times are the same too, except that FFmpeg does not count from the first one, and is wrong
for a few frames of AC-3 at the start. Seeking finds the right places. DVB subtitles,
teletext and captions were compared with the parts in the files. None of the files is
encrypted, so this was only tested with files made by hand.

Other recordings were tried with 14 public files: 4 of TiVo and an archive of one, an encrypted
one, one of Topfield, and 7 of PVA. Of two large ones, only the first 60 and 20 MB were
used. Pictures and sound are the same as in FFmpeg, except for a zero that belongs to the
next picture in a few places. The times are the same too, up to where the clock starts
again. FFmpeg stops at the damaged part of one PVA file and loses sound in two others. For
these, the contents were put into a program stream, which FFmpeg reads the same way.
Seeking finds the right places. No real files of TiVo with AC-3, from its first recorders
for satellite, or encrypted ones with a transport stream were found, and none from
Topfield's recorders for HD. AC-3, divided headers and an encrypted transport stream were
tested with files made by hand.

MXF was tried with 124 public files, many of them from reports of errors. 23 of these
were only the first 42 MB of larger ones. 122 can be read. The other two have no start,
or something else in them. Of 54,000 packets, all that FFmpeg reads as well have the same
contents, except around damaged parts and at the end of some files, where FFmpeg adds what
does not belong to a picture. The times are the same too, except that FFmpeg does not
count from the start of the program. Seeking finds the right places. AVC-Intra with
the parameter sets of this library was decoded and has the same pictures as in FFmpeg.
FFV1 was only tested with files of FFmpeg, and encryption and subtitles with files made by
hand. VC-1, HEVC, CineForm, AAC, AC-3 and MP2 in MXF were not tested at all.


DV was tried with 16 public files, GXF with 6 and LXF with 11, and AVI with the 14
that have DV. Large ones were cut off after 40 MB. Pictures and sound are the same as in
FFmpeg, except for zeros after the end of a picture, and seeking finds the right places.
In damaged files, this library finds more. No real files with DVCPRO HD, or with H.264
in GXF, were found.

RealMedia was tried with 259 public files from the web, with all codecs
above. 78 of these were only the first 6 MB of larger ones. 3.9 million packets have the
same contents as in FFmpeg. The others are around damaged parts and at the end of files
that are cut off, where FFmpeg often stops and this library goes on. The times are the
same too, except where FFmpeg does not find the right ones. FFmpeg reads files with
several bit rates only in part. For 17 of these, the pictures that this library finds were
decoded, and the only errors were some that FFmpeg also reports for what it reads itself.

ASF was tried with 201 public files from the web. 79 of these were only the first
4 MB of larger ones. All 276,000 whole packets are the same as in FFmpeg, and seeking
finds the right places. None of these files has DRM or WMV 9 with B-frames, which were
only tested with small files made by hand. The same goes for sound that was mixed up.

Ogg was tried with 234 public files, many of them only the first 5 or 6 MB. 17 of these
are OGM, and 3 are of its first version. The packets are the same as in FFmpeg, or in
mkvmerge where FFmpeg fails, except where this library divides or joins pictures as in
AVI. Two files are damaged so much that nothing reads them. Seeking finds the right
places. No real files with Dirac or Kate were found: Kate was tested with one of libkate,
and Dirac and the Skeleton's languages with files made by hand.

The other formats were so far only tested with files made by FFmpeg or by hand, and not
with real discs, broadcasts, old AVI files without DV or FLV files of websites. For DVDs and Video CDs, files made by
mplex, dvdauthor, spumux and vcdimager were tried once as well. Files of DVD
recorders were only imitated by joining others.

PGS, DTS-HD, AC-3 inside TrueHD, and the languages and
pages of DVB subtitles and teletext were only tested with small streams made by
hand. The same goes for subtitle files in AVI, H.264 that is stored as in MP4, and
damaged indexes. VVC, VC-1 and WMV 9 outside of ASF, MP1 and 3D video (MVC) were not tested at all.
In FLV, VP6, VVC, encrypted tracks, text, several tracks, and Opus, FLAC and AC-3 were
only tested with small streams made by hand, or not at all.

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

`Format::detect` tells from the first 2 KB whether this library can read a file. DVR-MS
looks like other ASF files there, and needs 128 KB.

Unlike in MP4 and Matroska, H.264 and HEVC have start codes here, and the
parameter sets are in the packets, or for FLV and some AVI, ASF and MXF files in
`Track::config`. For
[r264-tracer](https://github.com/Xzpy909/r264-tracer), divide them into NAL units:

```rust
decoder.set_timestamp(packet.time);
for unit in r264_tracer::nal::annex_b_units(&packet.data) {
    decoder.decode_nal(unit)?;
}
```

AAC in most formats has an ADTS header before each frame, which `AdtsReader` of
[aac-tracer](https://github.com/Xzpy909/aac-tracer) reads. In FLV, ASF, RealMedia and
some AVI files it has none, and `Track::config` has what the decoder needs.

To see what is in a file:

```sh
cargo run --release --example packets -- clip.ts
```

## Plan

1. **MPEG-TS and M2TS** (done)
2. **AVI and MPEG-PS** (done)
3. **FLV and WMV** (done)
4. **Older web formats:** RealMedia and Ogg video (done)
5. **Cameras and studios:** MXF, GXF, LXF, raw DV (done)
6. **TV recordings:** WTV, DVR-MS, TiVo, Topfield, PVA (done)
7. **Raw video:** NUT, Y4M (done)
8. **Games and history:** Bink, Smacker, FLIC, Amiga ANIM, CRI, PSP, NSV, VIVO (done)

`Reader`, `Track` and `Packet` are the same for all formats. What is special about
a format is in a folder of its own, such as `src/ts` and `src/ps`. `src/frames`
divides streams into pictures and frames of sound, and `src/pes.rs` reads PES
packets. `src/windows.rs` has the headers and codec names of Windows, which are also
in WMV. `src/dv` reads frames of DV and the sound in them, also for AVI, and
`src/server` reads both GXF and LXF, and `src/media_center` both WTV and DVR-MS.
`src/animation` reads Bink, Smacker, FLIC and ANIM, and `src/flow` USM, NSV and VIVO.
`src/nut` and `src/y4m.rs` share nothing with the others but the names of codecs.
`src/pva.rs` and `src/tivo` only find the packets of their formats, and `src/ps` does the
rest, also for PMF. `src/lengths.rs` converts H.264, HEVC and VVC that are stored as in MP4.

## Tests

`cargo test` needs nothing but Rust. The clips in `tests/data` were made with
`tests/data/generate.sh` from synthetic pictures and sound, and are compared with
what FFmpeg reads from them. `tests/structure.rs` and `tests/program_stream.rs`
build streams by hand for what FFmpeg does not write, and so do `tests/dv.rs`,
`tests/server.rs`, `tests/mxf.rs`, `tests/recorders.rs`, `tests/media_center.rs`,
`tests/animation.rs`, `tests/nut.rs`, `tests/y4m.rs`, `tests/consoles.rs` and
`tests/early_web.rs`. One
clip, `clip.ogm`, comes from
ogmtools.

Larger tests run on request. This one makes 41 files with FFmpeg, with many codecs
and layouts, 15 AVI files, 11 FLV files, 9 ASF files, 4 RealMedia files,
6 Ogg files, 4 DV files, 3 GXF files,
11 MXF files, 4 WTV files, 12 NUT files and 13 Y4M files, and compares every packet. It also seeks in longer files, and needs
2.5 GB for a large one:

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

If you pass on video-container-tracer or a program that contains it, please give credit:
keep the copyright line and the text of the license that you chose. With the Apache
License, [NOTICE](NOTICE) belongs to it too.
