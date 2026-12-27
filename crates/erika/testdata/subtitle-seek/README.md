# Subtitle seek fixtures

Small synthetic Matroska files test what a seek shows on screen. The source
material consists of the adjacent SubRip files, generated bitmap rectangles
and solid colors. They
are distributed under the repository root's MPL-2.0 license.

- `long.mkv`: one video stream and one subtitle stream (track 1) with a cue
  from 0 to 50 s, so a seek to 40 s lands inside a cue that began long before
  the seek's keyframe, plus cues at 10 s and 30 s.
- `two-tracks.mkv`: one video stream and two subtitle streams (tracks 1 and
  2) whose cues cover 40-50 s and 56-59 s with different text.
- `switch-track.mkv`: one video stream and two subtitle streams; track 1 has
  a cue at 0-1 s, track 2 one cue from 35 to 45 s, which is on at a switch
  to track 2 at 40 s although it began before that.
- `bitmap.mkv` has a black 320×180 H.264 video and three bitmap tracks
  (PGS, DVD and DVB). A red and translucent green rectangle appears at
  the lower left. At 39 seconds it clears, then a blue and green rectangle
  appears at the upper right from 41 to 47 seconds. The DVB page times
  out at 30 seconds. From 63 to 66 seconds the PGS track updates the palette
  of the earlier object and reuses its pixels at the lower left. The native
  and browser tests use the same file.

`./generate.sh` requires Python 3 and FFmpeg with the libx264, DVD and DVB
subtitle encoders. The script refreshes `SHA256SUMS` so CI can verify the
committed files. The bytes depend on the FFmpeg version.
