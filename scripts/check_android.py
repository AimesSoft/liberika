"""Build Erika's Rust library tests and run them on the selected adb device.

Set ANDROID_NDK_HOME and, for multiple devices, ANDROID_SERIAL. Install the
matching Rust target first. Extra arguments go to the Rust test harness, e.g.
python3 scripts/check_android.py renderer::wgpu:: --test-threads=1
"""

import json
import os
from pathlib import Path
import platform
import re
import shlex
import shutil
import subprocess
import sys
import tempfile

from ci_paths import ANDROID

ROOT = Path(__file__).resolve().parents[1]


def build(target):
    rust = target["rust_target"]
    key = rust.replace("-", "_")
    ndk = Path(os.environ["ANDROID_NDK_HOME"]).resolve()
    host = {"Darwin": "darwin-x86_64", "Linux": "linux-x86_64"}[platform.system()]
    prebuilt = ndk / "toolchains/llvm/prebuilt" / host
    tools = prebuilt / "bin"
    clang = target["clang_target"] + os.environ.get("ANDROID_API_LEVEL", "26")
    env = dict(os.environ, ERIKA_NATIVE_PROFILE="lgpl", ERIKA_NATIVE_TARGET=rust)
    env.update({
        "CC_" + key: str(tools / (clang + "-clang")),
        "CXX_" + key: str(tools / (clang + "-clang++")),
        "AR_" + key: str(tools / "llvm-ar"),
        "CARGO_TARGET_" + key.upper() + "_LINKER": str(tools / (clang + "-clang")),
        "BINDGEN_EXTRA_CLANG_ARGS_" + key: shlex.join(
            ["--target=" + clang, "--sysroot=" + str(prebuilt / "sysroot")]
        ),
        "LIBCLANG_PATH": str(prebuilt / "lib"),
    })
    subprocess.run([
        "cargo", "run", "--locked", "-p", "xtask", "--", "deps", "build",
        "--all", "--profile", "lgpl", "--target", rust,
    ], cwd=ROOT, env=env, check=True)
    result = subprocess.run([
        "cargo", "test", "--locked", "-p", "erika", "--target", rust, "--lib",
        "--features", "wgpu", "--no-run", "--message-format=json-render-diagnostics",
    ], cwd=ROOT, env=env, stdout=subprocess.PIPE, text=True, check=True)
    binary, = (
        msg["executable"] for msg in map(json.loads, result.stdout.splitlines())
        if msg["reason"] == "compiler-artifact" and msg["target"]["name"] == "erika"
        and msg["profile"]["test"] and msg["executable"]
    )
    runtime = prebuilt / "sysroot/usr/lib" / target["cxx_runtime_target"] / "libc++_shared.so"
    return binary, runtime, tools / "llvm-strip"


def main(args):
    # Pin the transport for all commands, even if another device connects
    # while the build is running.
    serial = subprocess.check_output(["adb", "get-serialno"], text=True).strip()
    adb = ["adb", "-s", serial]
    abi = subprocess.check_output(adb + ["shell", "getprop ro.product.cpu.abi"], text=True).strip()
    target = next((row for row in ANDROID if row["abi"] == abi), None)
    if not target:
        sys.exit(f"Unsupported Android ABI {abi!r}")
    binary, runtime, strip = build(target)
    if not any(arg.startswith("--test-threads") for arg in args):
        args.append("--test-threads=1")
    with tempfile.TemporaryDirectory() as staging:
        local = Path(staging)
        subprocess.run([strip, "--strip-debug", binary, "-o", local / "tests"], check=True)
        shutil.copyfile(runtime, local / runtime.name)
        for name in ("crates/erika/Cargo.toml", "crates/erika/testdata",
                     "crates/erika/assets/anime4k", "packages/erika_web/renderer_webgpu.js"):
            dest = local / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            if (ROOT / name).is_dir():
                shutil.copytree(ROOT / name, dest)
            else:
                shutil.copyfile(ROOT / name, dest)
        remote = subprocess.check_output(
            adb + ["shell", "mktemp -d /data/local/tmp/erika.XXXXXXXX"], text=True
        ).strip()
        if not re.fullmatch(r"/data/local/tmp/erika\.[A-Za-z0-9]{8}", remote):
            sys.exit(f"Unexpected device temporary directory {remote!r}")
        try:
            subprocess.run(adb + ["push", staging + "/.", remote + "/"], check=True)
            command = (
                f'cd {remote} && chmod 700 tests && mkdir tmp && '
                'ERIKA_TEST_MANIFEST_DIR="$PWD/crates/erika" TMPDIR="$PWD/tmp" '
                'HOME="$PWD" LD_LIBRARY_PATH=. ./tests ' + shlex.join(args)
            )
            return subprocess.run(adb + ["shell", "-T", command]).returncode
        finally:
            subprocess.run(adb + ["shell", f"rm -rf {remote}"], check=True)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
