#!/usr/bin/env python3
"""Generate small, redistributable browser playback fixtures with system FFmpeg."""
from pathlib import Path
import shutil
import subprocess
ROOT=Path(__file__).resolve().parents[1]
OUT=ROOT/'target/web/fixtures'
OUT.mkdir(parents=True,exist_ok=True)
def ffmpeg(*args):
    subprocess.run(['ffmpeg','-hide_banner','-loglevel','error','-y',*map(str,args)],check=True)
ffmpeg('-f','lavfi','-i','testsrc2=size=640x360:rate=24:duration=12','-f','lavfi','-i','sine=frequency=440:sample_rate=48000:duration=12','-i',ROOT/'crates/erika/testdata/web/subtitles.ass','-map','0:v','-map','1:a','-map','2:s','-c:v','libx264','-preset','ultrafast','-pix_fmt','yuv420p','-g','48','-bf','2','-c:a','aac','-c:s','ass','-attach',ROOT/'crates/erika/assets/subfont.ttf','-metadata:s:t','mimetype=application/x-truetype-font',OUT/'test.mkv')
ffmpeg('-f','lavfi','-i','testsrc2=size=480x270:rate=24:duration=5','-f','lavfi','-i','sine=frequency=220:sample_rate=48000:duration=5','-c:v','libvpx-vp9','-deadline','realtime','-cpu-used','8','-c:a','libopus',OUT/'test.webm')
ffmpeg('-f','lavfi','-i','testsrc2=size=320x180:rate=24:duration=5','-f','lavfi','-i','sine=frequency=220:sample_rate=48000:duration=1','-c:v','libx264','-preset','ultrafast','-c:a','aac',OUT/'audio-tail.mp4')
# The audio stops for longer than the player reads ahead, then resumes.
ffmpeg('-f','lavfi','-i','testsrc2=size=320x180:rate=24:duration=7','-f','lavfi','-i',"sine=frequency=220:sample_rate=48000:duration=7,aselect='lt(t,1)+gte(t,5)'",'-c:v','libx264','-preset','ultrafast','-g','24','-c:a','aac',OUT/'audio-hole.mkv')
# Cues that began long before a seek's read-back window: 1-85 s at the top and
# 4-18 s at the bottom of a black picture, one keyframe every 2 s.
ffmpeg('-f','lavfi','-i','color=c=black:size=320x180:rate=8:duration=90','-i',ROOT/'crates/erika/testdata/web/long-cues.ass','-map','0:v','-map','1:s','-c:v','libx264','-preset','ultrafast','-pix_fmt','yuv420p','-g','16','-c:s','ass',OUT/'long-cues.mkv')
# The two text tracks never overlap. Switching tracks while paused must
# immediately clear a previous cue. Reuse the silent black video.
text = ROOT / 'crates/erika/testdata/web'
shutil.copyfile(text.parent/'subtitle-seek/bitmap.mkv', OUT/'bitmap-tracks.mkv')
ffmpeg('-i', OUT/'long-cues.mkv', '-i', text/'embedded.srt', '-i', text/'embedded.vtt',
       '-map', '0:v', '-map', '1:s', '-map', '2:s', '-c', 'copy',
       '-metadata:s:s:0', 'language=eng', '-metadata:s:s:1', 'language=jpn', OUT/'text-tracks.mkv')
ffmpeg('-i', OUT/'long-cues.mkv', '-i', text/'embedded.srt',
       '-map', '0:v', '-map', '1:s', '-c:v', 'copy', '-c:s', 'mov_text', OUT/'text-tracks.mp4')
# MPEG-TS carries Annex B parameter sets in-band and AAC in ADTS frames.
ffmpeg('-i', OUT/'test.mkv', '-map', '0:v', '-map', '0:a', '-c', 'copy',
       '-f', 'mpegts', OUT/'avc-adts.ts')
# The fade exposes stale frames in a capture immediately after seek. Its
# only IDR is at t=0, well before a five-second read-back from t=13.
ffmpeg('-f', 'lavfi', '-i', 'color=c=0x456799:size=640x360:duration=16:rate=30,fade=in:d=16',
       '-c:v', 'libx264', '-preset', 'veryfast', '-g', '480', '-bf', '2',
       '-x264-params', 'scenecut=0', '-an',
       '-f', 'mpegts', OUT/'long-gop.ts')
# H.264 recovery points can carry AV_PKT_FLAG_KEY without an IDR slice.
ffmpeg('-i', OUT/'long-cues.mkv', '-map', '0:v', '-t', '16',
       '-c:v', 'libx264', '-preset', 'veryfast', '-g', '16', '-an',
       '-x264-params', 'scenecut=0:open-gop=1:b-adapt=0', '-f', 'mpegts', OUT/'open-gop.ts')
encoders = subprocess.check_output(['ffmpeg', '-hide_banner', '-encoders'], text=True)
if 'libx265' in encoders:
    ffmpeg('-i', OUT/'long-cues.mkv', '-map', '0:v', '-t', '12',
           '-c:v', 'libx265', '-preset', 'ultrafast', '-an',
           '-x265-params', 'pools=2:frame-threads=1:log-level=error:repeat-headers=1:keyint=16',
           '-f', 'mpegts', OUT/'hevc.ts')
else:
    (OUT/'hevc.ts').unlink(missing_ok=True)
# Exercise each combination of browser and FFmpeg decoding, including delayed
# video frames and AVI muxers that write a PCM block alignment for DTS.
for name, video, audio in [
    ('xvid', ['-c:v', 'mpeg4', '-vtag', 'XVID', '-bf', '2'], ['-c:a', 'libmp3lame']),
    ('mjpeg', ['-c:v', 'mjpeg'], ['-c:a', 'pcm_s16le']),
    ('mpeg2', ['-vf', 'setfield=tff', '-c:v', 'mpeg2video', '-bf', '2',
               '-flags', '+ildct+ilme'], ['-c:a', 'ac3']),
    ('mp2', ['-c:v', 'mpeg2video'], ['-c:a', 'mp2']),
    ('dts', ['-c:v', 'mpeg4', '-bf', '2'], ['-c:a', 'dca', '-strict', '-2']),
]:
    ffmpeg('-f', 'lavfi', '-i', 'testsrc2=size=320x180:rate=24:duration=3',
           '-f', 'lavfi', '-i', 'sine=frequency=250:sample_rate=48000:duration=3',
           *video, '-g', '12', '-ac', '2', *audio, OUT/f'{name}.avi')
ffmpeg('-i', OUT/'test.mkv', '-t', '4', '-map', '0:v', '-map', '0:a', '-map', '0:a', '-map', '0:a',
       '-c:v', 'copy', '-c:a:0', 'pcm_s16le', '-c:a:1', 'copy', '-c:a:2', 'wavpack', OUT/'mixed-audio.mkv')
# An embedded JPEG must not turn an audio-only file into a playable video.
ffmpeg('-i', OUT/'test.mkv', '-t', '1', '-map', '0:a', '-map', '0:v',
       '-c:a', 'copy', '-c:v', 'mjpeg', '-frames:v', '1', '-disposition:v', 'attached_pic',
       OUT/'cover.m4a')
print(OUT)
