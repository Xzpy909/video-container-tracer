#!/bin/sh
# Makes the clips in this folder with FFmpeg from its synthetic sources, and for
# each a list of its packets as ffprobe reads them: stream, time, decoding time,
# size, flags (K for a key packet) and CRC-32.
set -eu
cd "$(dirname "$0")"

make() { # file, then options for the output
    file=$1
    shift
    ffmpeg -v error -y -f lavfi -i testsrc2=size=64x48:rate=25:duration=2 \
        -f lavfi -i sine=frequency=440:sample_rate=48000:duration=2 \
        -fflags +bitexact -flags:v +bitexact -flags:a +bitexact "$@" "$file"
    ffprobe -v error -show_data_hash crc32 -of compact=p=0:nk=1 -show_entries \
        packet=stream_index,pts,dts,size,flags,data_hash "$file" |
        sed 's/CRC32://; s/|/ /g; s/ *$//' >"$file.packets"
}

h264="-c:v libx264 -preset slow -crf 40 -g 12 -bf 2 -pix_fmt yuv420p"

# As in a broadcast, with a name and a language.
make clip.ts $h264 -c:a aac -b:a 24k -metadata:s:a language=fre \
    -metadata service_name=Moonforge -metadata service_provider=Calypso
# Interlaced MPEG-2, and MP2.
make mpeg2.ts -c:v mpeg2video -b:v 60k -g 12 -bf 2 -flags +ildct+ilme \
    -aspect 16:9 -c:a mp2 -ac 1 -b:a 32k
# MPEG-4 with B-frames and MP3, as in many AVI files.
make clip.avi -c:v mpeg4 -vtag DX50 -b:v 60k -g 12 -bf 2 -c:a libmp3lame -ac 1 -b:a 32k
# As on a Blu-ray disc: AC-3 and uncompressed sound.
make clip.m2ts $h264 -map 0 -map 1 -map 1 -mpegts_m2ts_mode 1 -c:a:0 ac3 -b:a:0 96k \
    -c:a:1 pcm_bluray -ac:a:1 1 -t 0.6
# As on a DVD, and MPEG-1 as on a Video CD.
make clip.vob -c:v mpeg2video -b:v 60k -g 12 -bf 2 -aspect 16:9 -c:a ac3 -b:a 96k
make mpeg1.mpg -c:v mpeg1video -b:v 60k -g 12 -bf 2 -c:a mp2 -ac 1 -b:a 32k -f mpeg
# H.264 and AAC as on video sites, and the older codecs of Flash.
make clip.flv $h264 -c:a aac -b:a 24k
make flash.flv -c:v flv1 -b:v 60k -g 12 -c:a libmp3lame -ar 22050 -ac 1 -b:a 32k
# Windows Media.
make clip.wmv -c:v wmv2 -b:v 60k -g 12 -c:a wmav2 -ac 1 -b:a 32k
# RealVideo G2 and AC-3.
make clip.rm -c:v rv20 -b:v 60k -g 12 -c:a ac3 -ac 1 -b:a 32k
# Ogg with Theora and Vorbis, and with VP8 and Opus.
make clip.ogv -c:v libtheora -b:v 60k -g 12 -c:a libvorbis -ac 1 -q:a 0
make vp8.ogv -c:v libvpx -b:v 60k -g 12 -c:a libopus -ac 1 -b:a 16k
# MXF as from a camera, with interlaced MPEG-2 and two tracks of uncompressed sound.
make clip.mxf -map 0 -map 1 -map 1 -c:v mpeg2video -b:v 60k -g 12 -bf 2 \
    -flags +ildct+ilme -aspect 16:9 -c:a pcm_s16le -ac 1 -t 0.6
# As from Windows Media Center.
make clip.wtv -c:v mpeg2video -b:v 60k -g 12 -bf 2 -c:a mp2 -ac 1 -b:a 32k
# NUT with B-frames, and uncompressed pictures.
make clip.nut -c:v mpeg4 -b:v 60k -g 12 -bf 2 -c:a libmp3lame -ac 1 -b:a 32k \
    -metadata:s:a language=fre -metadata:s:a title=Moonforge
make clip.y4m -map 0 -c:v wrapped_avframe -pix_fmt yuv411p -aspect 16:9 -t 0.2
# OGM with Xvid, MP3 and text, which needs ogmmerge of ogmtools.
ffmpeg -v error -y -f lavfi -i testsrc2=size=64x48:rate=25:duration=2 \
    -f lavfi -i sine=frequency=440:sample_rate=48000:duration=2 -fflags +bitexact \
    -flags:v +bitexact -c:v mpeg4 -vtag XVID -b:v 60k -g 12 \
    -c:a libmp3lame -ac 1 -b:a 32k part.avi
printf '1\n00:00:00,250 --> 00:00:00,900\nMoonforge\n\n2\n00:00:01,200 --> 00:00:01,750\n<i>Whiplash</i>\nCalypso\n\n' >part.srt
ogmmerge -o clip.ogm part.avi -c LANGUAGE=English part.srt >/dev/null
rm part.avi part.srt
ffprobe -v error -show_data_hash crc32 -of compact=p=0:nk=1 -show_entries \
    packet=stream_index,pts,dts,size,flags,data_hash clip.ogm |
    sed 's/CRC32://; s/|/ /g; s/ *$//' >clip.ogm.packets
