# MPEG-TS seek fixture

`bframes.mpegts` is a silent, synthetic fade generated with FFmpeg 7.1.1 and
libx264. It has four pictures per second, two B pictures between references,
a nonzero container start (1.9 seconds) and IDR pictures at media times 0 and
8 seconds. Its first DTS precedes its first PTS by half a second. Both the Rust
demuxer tests and the WebAssembly worker tests use these same bytes.

```sh
ffmpeg -f lavfi -i 'color=c=0x345678:size=160x90:rate=4:duration=16,drawbox=x=54:y=26:w=52:h=38:c=white:t=fill,fade=in:d=16' \
  -pix_fmt yuv420p -c:v libx264 -preset veryfast -x264-params 'scenecut=0:b-adapt=0' \
  -g 32 -bf 2 -an -pat_period 10 -sdt_period 10 -f mpegts bframes.mpegts
```

The checked-in file's SHA-256 is
`542f9cd7e7bff642f876bae089f73612d2ab0b17bdcc0841d3b11ba1375f5787`.
Other encoder versions may produce different bytes.

`open-gop.mpegts` has an IDR only at the start. Later GOPs use H.264 recovery
points that FFmpeg can decode but WebCodecs cannot use as an initial IDR.

```sh
ffmpeg -f lavfi -i 'color=c=0x345678:size=64x64:rate=5:duration=7,fade=in:d=7' \
  -pix_fmt yuv420p -c:v libx264 -preset veryfast -x264-params 'scenecut=0:open-gop=1:b-adapt=0' \
  -g 5 -bf 2 -an -pat_period 10 -sdt_period 10 -f mpegts open-gop.mpegts
```

The checked-in file's SHA-256 is
`679f57ea01829e2b4192ec16404f061d9c3ffac42533d419e670362f78b9ae69`.
