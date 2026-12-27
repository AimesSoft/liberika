#!/usr/bin/env python3
"""Rebuild bitmap.mkv using FFmpeg with libx264, DVD and DVB subtitle encoders.

The source artwork is generated here. Each display set contains an 80x24
rectangle on a 320x180 canvas. FFmpeg normalizes the first PTS to zero.
"""
from pathlib import Path
from struct import pack
import subprocess
import tempfile


def pgs_fixture():
    data = bytearray()

    def segment(kind, payload=b''):
        data.extend(pack('>2sIIBH', b'PG', timestamp * 90000, 0, kind, len(payload)))
        data.extend(payload)

    width, height = 80, 24
    events = [
        (1, 24, 132), (40, None, None), (42, 180, 54), (48, None, None),
        (64, 24, 132), (67, None, None),
    ]
    for seq, (timestamp, x, y) in enumerate(events):
        visible = x is not None
        reuse = seq == 4
        state = 0x80 if visible and not reuse else 0
        pcs = pack('>HHBHBBBB', 320, 180, 0x10, seq, state, 0, 0, int(visible))
        if visible:
            pcs += pack('>HBBHH', 0, 0, 0, x, y)
        segment(0x16, pcs)
        if visible:
            segment(0x17, pack('>BBHHHH', 1, 0, x, y, width, height))
            if reuse:
                # No new object. Repaint the blue half of the 41 s object
                # red with a partial palette update after a 16 s gap.
                segment(0x14, bytes([0, 1, 3, 81, 240, 90, 255]))
                segment(0x80)
                continue
            # Entry index, limited-range BT.601 Y, Cr, Cb and opacity.
            palette = [
                (0, 16, 128, 128, 0),
                (1, 81, 240, 90, 255),
                (2, 145, 34, 54, 128),
                (3, 41, 110, 240, 255),
            ]
            segment(0x14, b'\0\0' + b''.join(bytes(c) for c in palette))
            # Left half opaque red, then blue. Right half translucent green.
            row = bytes([0, 0x80 | 40, 3 if seq else 1, 0, 0x80 | 40, 2, 0, 0])
            rle = row * height
            segment(0x15, b'\0\0\0\xc0' + (len(rle) + 4).to_bytes(3, 'big')
                    + pack('>HH', width, height) + rle)
        segment(0x80)
    return data


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as folder:
        source = Path(folder) / 'colors.sup'
        source.write_bytes(pgs_fixture())
        subprocess.run([
            'ffmpeg', '-hide_banner', '-loglevel', 'error', '-y',
            '-f', 'lavfi', '-i', 'color=c=black:size=320x180:rate=8:duration=70',
            '-fix_sub_duration', '-i', source, '-map', '0:v', '-map', '1:s', '-map', '1:s', '-map', '1:s',
            '-c:v', 'libx264', '-threads:v', '1', '-preset', 'ultrafast', '-g', '16',
            '-pix_fmt', 'yuv420p', '-flags:v', '+bitexact',
            '-c:s:0', 'copy', '-c:s:1', 'dvdsub', '-c:s:2', 'dvbsub',
            '-flags:s', '+bitexact', '-fflags', '+bitexact', '-f', 'matroska',
            Path(__file__).with_name('bitmap.mkv'),
        ], check=True)
