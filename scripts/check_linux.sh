#!/usr/bin/env bash
# Requires an X11 display and a PulseAudio-compatible server.
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
mkdir -p "$CARGO_TARGET_DIR"
CARGO_TARGET_DIR="$(cd "$CARGO_TARGET_DIR" && pwd)"
export CARGO_TARGET_DIR
# Direct source checks keep using the user's installed FFmpeg 8 by default.
# CI/release callers prepare the isolated SDK through linux_build_env.sh first.
if [[ "${ERIKA_USE_SYSTEM_LIBS:-1}" != 0 ]]; then
  bash scripts/build_linux_libass.sh
fi
BUILD_DIR="$CARGO_TARGET_DIR${CARGO_BUILD_TARGET:+/$CARGO_BUILD_TARGET}/debug"
cargo fmt --all -- --check
python3 packaging/tests/test_api_alignment.py -v
bash scripts/check_linux_rust_consumer.sh
if [[ "${ERIKA_LINUX_TEST_BACKTRACE:-0}" == 1 ]]; then
  # Only test executables run in GDB; dependency builds remain unchanged.
  # Cargo executes test binaries with each crate's directory as CWD, so the runner
  # path must be absolute.
  RUNNER="$PWD/scripts/linux_test_runner.sh"
  export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER="bash $RUNNER"
  export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER="bash $RUNNER"
fi
cargo test --locked -j "${ERIKA_BUILD_JOBS:-4}" -p erika -p erika_capi --features wgpu --lib -- --test-threads=2
cargo test --locked -p erika --features wgpu --test wgpu_artcnn -- --test-threads=1
cargo test --locked -p erika --features wgpu --test bitmap_subtitles -- --ignored --test-threads=1
cargo test --locked -p erika --features wgpu --lib pulse_audio_pause_resume_flush_and_reconfigure -- --ignored
# Restart only a private null-sink server. PipeWire-only desktops may not
# have the PulseAudio daemon, but both CI configurations install it.
if command -v pulseaudio >/dev/null && command -v pactl >/dev/null; then
  # scripts/with_linux_audio.sh installs this sink in its isolated server.
  # A regular desktop run must not send fixture audio to a hardware sink.
  if pactl list short sinks | awk '$2 == "erika_ci" && $3 == "module-null-sink.c" { found=1 } END { exit !found }'; then
    PULSE_SINK=erika_ci cargo test --locked -p erika --features wgpu --lib \
      presenter::audio_tests:: -- --ignored --test-threads=1
  fi
  (
    ERIKA_TEST_PULSE_DIR="$(mktemp -d)"
    export ERIKA_TEST_PULSE_DIR
    trap 'rm -rf -- "$ERIKA_TEST_PULSE_DIR"' EXIT
    export XDG_RUNTIME_DIR="$ERIKA_TEST_PULSE_DIR"
    export PULSE_RUNTIME_PATH="$XDG_RUNTIME_DIR/pulse"
    export PULSE_SERVER="unix:$PULSE_RUNTIME_PATH/native"
    # A distinct socket directory does not isolate org.PulseAudio1 on a
    # shared session bus. Keep the restart tests off the desktop/CI bus.
    session=()
    if command -v dbus-run-session >/dev/null; then
      session=(dbus-run-session --)
    else
      # Headless installs can run the native protocol without D-Bus.
      export DBUS_SESSION_BUS_ADDRESS="unix:path=$ERIKA_TEST_PULSE_DIR/no-session-bus"
    fi
    "${session[@]}" cargo test --locked -p erika --features wgpu --test pulse_recovery -- --ignored --test-threads=1
  )
fi
cargo build --locked -j "${ERIKA_BUILD_JOBS:-4}" -p linux_native_demo -p erika_capi
FIXTURE=crates/erika/testdata/playback/playback-fixture.mkv
"$BUILD_DIR/linux_native_demo" --x11 --smoke-seconds 5 --require-audio "$FIXTURE"
if [[ "${ERIKA_TEST_WAYLAND:-0}" == 1 ]]; then
  "$BUILD_DIR/linux_native_demo" --wayland --smoke-seconds 5 --require-audio "$FIXTURE"
fi
cc -std=c11 -Wall -Wextra -Werror examples/linux_native_demo/capi_smoke.c \
  -I crates/erika_capi/include -L "$BUILD_DIR" \
  -Wl,-rpath,"$BUILD_DIR" -lerika_capi -lX11 \
  -o "$BUILD_DIR/linux_capi_smoke"
"$BUILD_DIR/linux_capi_smoke" "$FIXTURE"
# Exercise the Flutter pixel path on CPU-only CI. The separate hardware
# check still requires a real GPU and verifies that no software frames ran.
cc -D_DEFAULT_SOURCE -std=c11 -Wall -Wextra -Werror \
  examples/linux_native_demo/capi_texture_smoke.c -I crates/erika_capi/include \
  -L "$BUILD_DIR" -Wl,-rpath,"$BUILD_DIR" -lerika_capi -o "$BUILD_DIR/capi_texture_smoke"
ERIKA_HWDEC=software "$BUILD_DIR/capi_texture_smoke" "$FIXTURE" --software
c++ -std=c++17 -pthread -Wall -Wextra -Werror \
  packages/erika_flutter/linux/tests/texture_pixels_test.cpp -o "$BUILD_DIR/texture_pixels_test"
"$BUILD_DIR/texture_pixels_test"
cc -std=c11 -Wall -Wextra -Werror examples/linux_native_demo/strict_frames.c \
  -I crates/erika_capi/include -L "$BUILD_DIR" \
  -Wl,-rpath,"$BUILD_DIR" -lerika_capi \
  -o "$BUILD_DIR/linux_strict_frames"
"$BUILD_DIR/linux_strict_frames" gpu "$FIXTURE"
"$BUILD_DIR/linux_strict_frames" zero "$FIXTURE"
