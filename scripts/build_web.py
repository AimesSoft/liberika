#!/usr/bin/env python3
"""Build the complete liberika browser package from the pinned native sources.

Requires emsdk 4.0.23 (or EMCC on PATH), Rust wasm32-unknown-unknown,
wasm-bindgen-cli 0.2.130, CMake, Meson, Ninja, make and pkg-config.
No globally installed SDK or native artifacts are modified.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess

from web_npm_package import GUIDES, REPOSITORY, workspace_version

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / 'target/web-build'
PREFIX = BUILD / 'prefix'
OUT = ROOT / 'target/web'
SRC = ROOT / 'third_party/src'
ENV = os.environ.copy()
JOBS = str(min(os.cpu_count() or 4, 12))


def run(args, cwd=ROOT):
    print('+', ' '.join(map(str, args)), flush=True)
    subprocess.run(list(map(str, args)), cwd=cwd, env=ENV, check=True)


def meson(name, source, options):
    directory = BUILD / name
    if not (directory / 'build.ninja').exists():
        run(['meson', 'setup', directory, SRC / source, '--cross-file', BUILD / 'emscripten.ini', '--prefix', PREFIX,
             '--libdir=lib', '--default-library=static', '--buildtype=release', *options])
    run(['meson', 'compile', '-C', directory, '-j', JOBS])
    run(['meson', 'install', '-C', directory])


def build_zlib():
    # Matroska often stores subtitle tracks with zlib content encoding.
    # The demuxer can undo that only when FFmpeg is built with zlib.
    source = SRC / 'zlib-1.3.2'
    directory = BUILD / 'zlib'
    marker = PREFIX / 'lib/libz.a'
    if marker.exists() and (PREFIX / 'include/zlib.h').exists():
        return
    if directory.exists():
        shutil.rmtree(directory)
    shutil.copytree(source, directory)
    env = ENV.copy()
    env['CC'] = shutil.which('emcc', path=ENV['PATH'])
    env['AR'] = shutil.which('emar', path=ENV['PATH'])
    env['RANLIB'] = shutil.which('emranlib', path=ENV['PATH'])
    # zlib's configure reads CC, AR and RANLIB from the environment.
    subprocess.run(['./configure', '--static', f'--prefix={PREFIX}'], cwd=directory, env=env, check=True)
    subprocess.run(['make', '-j', JOBS], cwd=directory, env=env, check=True)
    subprocess.run(['make', 'install'], cwd=directory, env=env, check=True)


def build_ffmpeg(name, prefix, options):
    directory = BUILD / name
    directory.mkdir(exist_ok=True, parents=True)
    args = [
        SRC / 'FFmpeg-n8.1.2/configure', f'--prefix={prefix}', '--target-os=none', '--arch=wasm32',
        '--enable-cross-compile', '--cc=emcc', '--cxx=em++', '--ar=emar', '--ranlib=emranlib', '--nm=emnm',
        '--disable-everything', '--disable-autodetect', '--disable-asm', '--disable-inline-asm',
        '--disable-x86asm', '--disable-pthreads', '--disable-network', '--disable-programs', '--disable-doc',
        '--disable-avdevice', '--disable-avfilter', '--enable-small',
        f'--extra-cflags=-O3 -I{prefix}/include', f'--extra-ldflags=-L{prefix}/lib', *options,
    ]
    stamp = directory / 'erika-config.args'
    config = json.dumps(list(map(str, args)))
    if not (directory / 'config.h').exists() or not stamp.exists() or stamp.read_text() != config:
        run(args, directory)
        stamp.write_text(config)
    run(['make', '-j', JOBS], directory)
    run(['make', 'install'], directory)


# Keep the decoder registry, pixel conversion and audio conversion out of media.wasm.
SOFTWARE = BUILD / 'software-prefix'


def build_software_libraries():
    build_ffmpeg('ffmpeg-software', SOFTWARE, [
        '--disable-avformat',
        '--enable-decoder=mpeg4,msmpeg4v1,msmpeg4v2,msmpeg4v3,mjpeg,mpeg1video,mpeg2video,'
        'h264,hevc,vp8,vp9,aac,mp2,mp3,ac3,eac3,dca,flac,alac,opus,vorbis,'
        'pcm_u8,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be,pcm_f32le,pcm_f32be,pcm_f64le',
    ])


def link_software_decoder():
    OUT.mkdir(parents=True, exist_ok=True)
    run(['emcc', ROOT / 'crates/erika/src/web/software.c', '-O3',
         '-I' + str(SOFTWARE / 'include'), '-L' + str(SOFTWARE / 'lib'),
         '-lavcodec', '-lswscale', '-lswresample', '-lavutil',
         '-sMODULARIZE=1', '-sEXPORT_ES6=1', '-sENVIRONMENT=worker', '-sFILESYSTEM=0',
         '-sALLOW_MEMORY_GROWTH=1', '-sMAXIMUM_MEMORY=536870912', '-sSTACK_SIZE=2097152',
         '-sEXPORTED_FUNCTIONS=["_malloc","_free"]', '-sEXPORTED_RUNTIME_METHODS=["ccall","UTF8ToString","HEAPU8","HEAPF32"]',
         '-o', OUT / 'software.js'])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--skip-native', action='store_true', help='reuse previously built Web C libraries')
    parser.add_argument('--without-fallback-font', action='store_true',
                        help='leave the font out; the page gives Player.create a fallbackFont of its own')
    args = parser.parse_args()
    sdk = Path(ENV.get('EMSDK', ROOT / 'target/web-tools/emsdk'))
    emdir = sdk / 'upstream/emscripten'
    if emdir.exists():
        ENV['PATH'] = str(emdir) + os.pathsep + ENV['PATH']
        ENV['EMSDK'] = str(sdk)
    for tool in ['emcc', 'em++', 'emcmake', 'emar', 'emranlib', 'meson', 'ninja', 'cmake', 'wasm-bindgen']:
        if not shutil.which(tool, path=ENV['PATH']):
            raise SystemExit(f'Missing {tool}. See docs/web.md for the pinned toolchain setup.')
    BUILD.mkdir(parents=True, exist_ok=True)
    OUT.mkdir(parents=True, exist_ok=True)
    PREFIX.mkdir(parents=True, exist_ok=True)
    ENV['PKG_CONFIG_LIBDIR'] = str(PREFIX / 'lib/pkgconfig')
    ENV['PKG_CONFIG_PATH'] = str(PREFIX / 'lib/pkgconfig')
    cross = "[binaries]\n" + '\n'.join(f"{key} = '{shutil.which(value, path=ENV['PATH'])}'" for key, value in
        [('c','emcc'),('cpp','em++'),('ar','emar'),('strip','emstrip'),('pkg-config','pkg-config')])
    cross += "\n[host_machine]\nsystem = 'emscripten'\ncpu_family = 'wasm32'\ncpu = 'wasm32'\nendian = 'little'\n[properties]\nneeds_exe_wrapper = true\n[built-in options]\nc_args = ['-O3']\ncpp_args = ['-O3']\n"
    (BUILD / 'emscripten.ini').write_text(cross)
    if not args.skip_native:
        run(['cargo', 'run', '-p', 'xtask', '--', 'deps', 'fetch', '--all'])
        run(['emcmake', 'cmake', '-S', SRC / 'freetype-VER-2-14-3', '-B', BUILD / 'freetype', '-G', 'Ninja',
             f'-DCMAKE_INSTALL_PREFIX={PREFIX}', '-DCMAKE_INSTALL_LIBDIR=lib', '-DCMAKE_BUILD_TYPE=Release', '-DBUILD_SHARED_LIBS=OFF',
             '-DFT_DISABLE_ZLIB=ON', '-DFT_DISABLE_BZIP2=ON', '-DFT_DISABLE_PNG=ON', '-DFT_DISABLE_HARFBUZZ=ON', '-DFT_DISABLE_BROTLI=ON'])
        run(['cmake', '--build', BUILD / 'freetype', '-j', JOBS])
        run(['cmake', '--install', BUILD / 'freetype'])
        meson('fribidi', 'fribidi-1.0.16', ['-Ddocs=false', '-Dbin=false', '-Dtests=false'])
        meson('harfbuzz', 'harfbuzz-14.2.1', [f'-D{k}=disabled' for k in ['glib','gobject','cairo','chafa','png','zlib','icu','freetype','tests','introspection','docs','utilities','subset','raster','vector','gpu','gpu_demo']])
        meson('libass', 'libass-0.17.5', [f'-D{k}=disabled' for k in ['test','compare','profile','fuzz','checkasm','fontconfig','directwrite','coretext','asm','libunibreak']] + ['-Drequire-system-font-provider=false'])
        build_zlib()
        build_ffmpeg('ffmpeg', PREFIX, [
            '--enable-zlib',
            '--disable-swscale', '--disable-swresample',
            '--enable-demuxer=mov,matroska,mpegts,avi,flv,ogg,mp3,aac,wav,flac,ass,srt,webvtt',
            '--enable-parser=h264,hevc,av1,vp9,mpeg4video,mpegvideo,mjpeg,aac,mpegaudio,ac3,dca,opus,vorbis,dvdsub,dvbsub',
            # Stream probing needs in-band parameter sets and AAC frame timing.
            '--enable-bsf=extract_extradata',
            '--enable-decoder=ass,ssa,subrip,webvtt,movtext,text,aac,pgssub,dvdsub,dvbsub',
        ])
        build_software_libraries()
    link_software_decoder()
    native = ROOT / 'crates/erika/src/web/media.c'
    # Pitch-preserving tempo for the worker audio path (vendored SoundTouch
    # 2.3.2, LGPL-2.1; the x86 MMX/SSE translation units are excluded).
    soundtouch = ROOT / 'crates/erika/src/web/soundtouch'
    tempo_sources = [ROOT / 'crates/erika/src/web/tempo.cpp'] + [
        soundtouch / 'source' / name for name in [
            'AAFilter.cpp', 'BPMDetect.cpp', 'FIFOSampleBuffer.cpp', 'FIRFilter.cpp',
            'InterpolateCubic.cpp', 'InterpolateLinear.cpp', 'InterpolateShannon.cpp',
            'PeakFinder.cpp', 'RateTransposer.cpp', 'SoundTouch.cpp', 'TDStretch.cpp',
            'cpu_detect_x86.cpp',
        ]
    ]
    exports = ['malloc','free','erika_set_default_family','erika_open','erika_close','erika_info','erika_read','erika_packet_data','erika_packet_size','erika_packet_stream','erika_packet_time','erika_packet_pts','erika_packet_dts','erika_packet_duration','erika_packet_key','erika_seek','erika_scan','erika_error','erika_subtitle_select','erika_subtitle_load','erika_subtitle_render','erika_subtitle_changed','erika_subtitle_mask_key','erika_subtitle_bitmaps','erika_subtitle_next_change','erika_image_next','erika_image_data','erika_image_width','erika_image_height','erika_image_stride','erika_image_x','erika_image_y','erika_image_color','erika_add_font',
               'erika_tempo_create','erika_tempo_set_tempo','erika_tempo_put','erika_tempo_receive','erika_tempo_flush','erika_tempo_destroy']
    subtitles = [native.with_name(f'subtitle_{unit}.c') for unit in ('track', 'masks', 'packets', 'bitmap')]
    run(['emcc', native, *subtitles, native.parent.parent/'ffmpeg/transport.c', *tempo_sources, '-O3', '-I'+str(PREFIX/'include'), '-I'+str(soundtouch/'include'), '-I'+str(soundtouch/'source'), '-L'+str(PREFIX/'lib'), '-lavformat', '-lavcodec', '-lavutil', '-lz', '-lass', '-lharfbuzz', '-lfribidi', '-lfreetype', '-lc++',
         '-sMODULARIZE=1', '-sEXPORT_ES6=1', '-sENVIRONMENT=worker', '-sALLOW_MEMORY_GROWTH=1', '-sMAXIMUM_MEMORY=536870912', '-sSTACK_SIZE=1048576', '-sASYNCIFY=1',
         '-sFILESYSTEM=0', '-sEXPORTED_FUNCTIONS='+json.dumps(['_'+s for s in exports]), '-sEXPORTED_RUNTIME_METHODS=["ccall","UTF8ToString","HEAPU8","HEAPF32"]', '-o', OUT/'media.js'])
    features = ['--no-default-features', '--features', 'libass'] if args.without_fallback_font else []
    run(['cargo', 'build', '-p', 'erika', '--lib', '--release', '--target', 'wasm32-unknown-unknown', *features])
    run(['wasm-bindgen', ROOT/'target/wasm32-unknown-unknown/release/erika.wasm', '--target', 'web', '--out-dir', OUT, '--out-name', 'erika_core'])
    for file in (ROOT/'packages/erika_web').glob('*'):
        if file.is_file() and file.suffix in ['.js','.json','.ts','.md']: shutil.copy2(file, OUT/file.name)
    shutil.copy2(ROOT/'examples/web_player/index.html', OUT/'index.html')
    package = json.loads((OUT/'package.json').read_text())
    package['version'] = workspace_version()
    (OUT/'package.json').write_text(json.dumps(package, indent=2)+'\n')
    # Rust embeds the fallback font and supplies it to libass at runtime.
    # Retire the extra file too when rebuilding an existing output directory.
    (OUT/'subfont.ttf').unlink(missing_ok=True)
    shutil.copy2(ROOT/'LICENSE', OUT/'LICENSE')
    readme = (OUT/'README.md').read_text()
    for guide, page in GUIDES:
        readme = readme.replace(f'](../../docs/{page})', f']({guide})')
        contents = (ROOT/'docs'/page).read_text()
        for other_guide, other_page in GUIDES:
            contents = contents.replace(f']({other_page})', f']({other_guide})')
        # Only the Web guides ship in the browser archive.
        contents = contents.replace('](danmaku_architecture',
                                    f']({REPOSITORY}/blob/v{package["version"]}/docs/danmaku_architecture')
        (OUT/guide).write_text(contents)
    (OUT/'README.md').write_text(readme)
    licenses = OUT/'licenses'; licenses.mkdir(exist_ok=True)
    shutil.copy2(ROOT/'crates/erika/assets/NOTICE.md', licenses/'FONT-NOTICE.md')
    shutil.copy2(ROOT/'packaging/LICENSE.Apache-2.0', licenses/'LICENSE.Apache-2.0')
    for source, names in [('FFmpeg-n8.1.2',['COPYING.LGPLv2.1']),('libass-0.17.5',['COPYING']),('harfbuzz-14.2.1',['COPYING']),('fribidi-1.0.16',['COPYING']),('freetype-VER-2-14-3',['docs/FTL.TXT','docs/GPLv2.TXT'])]:
        for name in names: shutil.copy2(SRC/source/name, licenses/(source+'-'+Path(name).name))
    shutil.copy2(soundtouch/'COPYING.TXT', licenses/'SoundTouch-COPYING.TXT')
    shutil.copy2(SRC/'zlib-1.3.2'/'LICENSE', licenses/'zlib-1.3.2-LICENSE')
    manifest = {p.name:hashlib.sha256(p.read_bytes()).hexdigest() for p in OUT.glob('*') if p.is_file() and p.name != 'build-manifest.json'}
    (OUT/'build-manifest.json').write_text(json.dumps(manifest, indent=2)+'\n')
    print(f'Browser package: {OUT}', flush=True)

if __name__ == '__main__': main()
