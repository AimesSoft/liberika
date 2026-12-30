use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(erika_shared_ffmpeg)");
    // Browser C dependencies are built and packaged by `cargo run -p xtask -- web build`.
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        return;
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=ERIKA_NATIVE_PROFILE");
    println!("cargo:rerun-if-env-changed=ERIKA_NATIVE_TARGET");
    println!("cargo:rerun-if-env-changed=ERIKA_FFMPEG_DIR");
    println!("cargo:rerun-if-env-changed=ERIKA_FFMPEG_SET");
    println!("cargo:rerun-if-env-changed=ERIKA_LIBASS_DIR");
    println!("cargo:rerun-if-env-changed=ERIKA_FREETYPE_DIR");
    println!("cargo:rerun-if-env-changed=ERIKA_HARFBUZZ_DIR");
    println!("cargo:rerun-if-env-changed=ERIKA_FRIBIDI_DIR");
    println!("cargo:rerun-if-env-changed=ERIKA_ALLOW_LEGACY_FFMPEG");
    println!("cargo:rerun-if-env-changed=ANDROID_API_LEVEL");
    println!("cargo:rerun-if-env-changed=ANDROID_NDK_HOME");
    println!("cargo:rerun-if-env-changed=ANDROID_NDK_ROOT");
    println!("cargo:rerun-if-env-changed=TVOS_DEPLOYMENT_TARGET");
    println!("cargo:rerun-if-env-changed=ERIKA_USE_SYSTEM_LIBS");
    println!("cargo:rerun-if-env-changed=ERIKA_TEST_LINUX_VULKAN");
    println!("cargo:rerun-if-env-changed=ERIKA_LINUX_D3D12_INTEROP");
    println!("cargo:rustc-check-cfg=cfg(erika_test_linux_vulkan)");
    println!("cargo:rerun-if-changed=src/renderer/ohos_native_buffer.vert");
    println!("cargo:rerun-if-changed=src/renderer/ohos_native_buffer.frag");
    println!("cargo:rerun-if-changed=src/renderer/ohos_native_buffer.vert.spv");
    println!("cargo:rerun-if-changed=src/renderer/ohos_native_buffer.frag.spv");

    let ffmpeg_version_major = emit_ffmpeg_version_cfg();
    enforce_bundled_ffmpeg_version(ffmpeg_version_major);

    // FFmpeg av_log bridge feeding the diagnostics log ring. A distro FFmpeg is
    // a shared library other components of the host process may configure, so
    // capture there is opt-in (see trace::FfmpegLogCapture::SharedLibrary).
    if use_system_libraries("ERIKA_FFMPEG_DIR") {
        println!("cargo:rustc-cfg=erika_shared_ffmpeg");
    }
    println!("cargo:rerun-if-changed=src/ffmpeg_log_bridge.c");
    println!("cargo:rerun-if-changed=src/ffmpeg/transport.c");
    println!("cargo:rerun-if-changed=src/ffmpeg/transport.h");
    let ffmpeg_includes = if use_system_libraries("ERIKA_FFMPEG_DIR") {
        pkg_config::Config::new()
            .cargo_metadata(false)
            .probe("libavformat")
            .expect("Erika requires FFmpeg development headers")
            .include_paths
    } else {
        vec![ffmpeg_dist_dir().join("include")]
    };
    cc::Build::new()
        .includes(&ffmpeg_includes)
        .file("src/ffmpeg_log_bridge.c")
        .file("src/ffmpeg/transport.c")
        .warnings(true)
        .compile("erika_ffmpeg_bridge");

    let target_os = env::var("CARGO_CFG_TARGET_OS").ok();
    println!("cargo:rustc-check-cfg=cfg(erika_d3d11_precompiled)");
    if cfg!(windows) && target_os.as_deref() == Some("windows") {
        compile_d3d11_shaders();
    }
    if target_os.as_deref() == Some("linux")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("ohos")
    {
        let pulse = pkg_config::Config::new()
            .probe("libpulse")
            .expect("Linux audio requires libpulse development files (Ubuntu: libpulse-dev)");
        println!("cargo:rerun-if-changed=src/linux_pulse.c");
        cc::Build::new()
            .file("src/linux_pulse.c")
            .includes(pulse.include_paths)
            .warnings(true)
            .compile("erika_linux_pulse");
        if env::var_os("CARGO_FEATURE_WGPU").is_some() {
            let avutil_includes = ffmpeg_includes;
            let vulkan = pkg_config::Config::new()
                .cargo_metadata(false)
                .probe("vulkan")
                .expect("Linux GPU interop requires Vulkan development headers");
            println!("cargo:rerun-if-changed=src/renderer/linux_vulkan.c");
            let mut bridge = cc::Build::new();
            if env::var("ERIKA_LINUX_D3D12_INTEROP").as_deref() == Ok("1") {
                bridge.define("ERIKA_LINUX_D3D12_INTEROP", None);
            }
            if env::var("ERIKA_TEST_LINUX_VULKAN").as_deref() == Ok("1") {
                println!("cargo:rustc-cfg=erika_test_linux_vulkan");
                bridge.define("ERIKA_TEST_LINUX_VULKAN", None);
            }
            println!("cargo:rerun-if-changed=src/renderer/linux_vulkan_test.c");
            bridge
                .file("src/renderer/linux_vulkan.c")
                .includes(&avutil_includes)
                .includes(&vulkan.include_paths)
                .warnings(true)
                .compile("erika_linux_vulkan");
            if env::var("ERIKA_LINUX_D3D12_INTEROP").as_deref() == Ok("1") {
                let directx = pkg_config::Config::new()
                    .cargo_metadata(false)
                    .probe("DirectX-Headers")
                    .expect("WSL interop requires DirectX-Headers development files");
                let mut directx_includes = Vec::new();
                let mut fallback_link_search = None;
                for path in &directx.include_paths {
                    for subdir in ["directx", "wsl/stubs"] {
                        let candidate = path.join(subdir);
                        if candidate.is_dir() {
                            directx_includes.push(candidate);
                        }
                    }
                    if fallback_link_search.is_none() {
                        if let Some(lib_dir) = path.parent().map(|root| root.join("lib")) {
                            if lib_dir.join("libDirectX-Headers.a").is_file() {
                                fallback_link_search = Some(lib_dir);
                            }
                        }
                    }
                    directx_includes.push(path.clone());
                }
                let va = pkg_config::Config::new()
                    .cargo_metadata(false)
                    .probe("libva")
                    .expect("WSL interop requires libva-dev");
                println!("cargo:rerun-if-changed=src/renderer/linux_wsl_d3d12.cpp");
                cc::Build::new()
                    .cpp(true)
                    .std("c++17")
                    .file("src/renderer/linux_wsl_d3d12.cpp")
                    .includes(&avutil_includes)
                    .includes(directx_includes)
                    .includes(va.include_paths)
                    .includes(&vulkan.include_paths)
                    .warnings(true)
                    .compile("erika_linux_wsl");

                // Static objects refer to GUIDs/libva after the archive.
                if directx.link_paths.is_empty() {
                    if let Some(lib_dir) = fallback_link_search {
                        println!("cargo:rustc-link-search=native={}", lib_dir.display());
                    }
                }
                pkg_config::Config::new().probe("DirectX-Headers").unwrap();
                pkg_config::Config::new().probe("libva").unwrap();
            }

            // Static bridge users need the loader after the archive on the
            // linker command line, especially with --as-needed executables.
            pkg_config::Config::new().probe("vulkan").unwrap();
        }
    }
    if matches!(target_os.as_deref(), Some("ios" | "tvos")) {
        println!("cargo:rustc-link-lib=framework=AudioToolbox");
    } else if target_os.as_deref() == Some("android") {
        for lib in [
            "android",
            "log",
            "dl",
            "m",
            "atomic",
            "aaudio",
            "camera2ndk",
            "mediandk",
        ] {
            println!("cargo:rustc-link-lib={lib}");
        }
        // liberika always includes C++ code through bundled SoundTouch, and the
        // libass/HarfBuzz path adds more C++ when that feature is enabled.
        // Keep the Android runtime dependency independent of Cargo features.
        println!("cargo:rustc-link-lib=dylib=c++_shared");
        if env::var_os("CARGO_FEATURE_WGPU").is_some() {
            compile_android_vulkan_shaders();
        }
    }

    if env::var("CARGO_FEATURE_LIBASS").is_err() {
        return;
    }

    println!("cargo:rerun-if-changed=src/libass_log_bridge.c");
    cc::Build::new()
        .file("src/libass_log_bridge.c")
        .warnings(true)
        .compile("erika_libass_log_bridge");

    if target_os.as_deref() == Some("linux")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("ohos")
        && env::var("ERIKA_USE_SYSTEM_LIBS").as_deref() != Ok("0")
    {
        // liberika's ordered memory-font fallback is an in-tree libass patch.
        // Keep it even when the distro supplies FFmpeg and the font libraries.
        let libass = env::var_os("ERIKA_LIBASS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                workspace_root()
                    .join("third_party/dist")
                    .join(env::var("TARGET").expect("Cargo target"))
                    .join("system/libass")
            });
        let archive = libass.join("lib/libass.a");
        println!("cargo:rerun-if-changed={}", archive.display());
        assert!(
            archive.is_file(),
            "Patched Linux libass is missing at {}. Run `bash scripts/build_linux_libass.sh` first.",
            archive.display()
        );
        // pkg-config may place /usr/lib first, where an unpatched libass.a
        // can exist. Use a unique name to guarantee selection of our archive.
        let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
        fs::copy(&archive, out_dir.join("liberika_patched_ass.a"))
            .expect("copy patched libass archive");
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=erika_patched_ass");
        for library in ["freetype2", "harfbuzz", "fribidi", "fontconfig"] {
            pkg_config::Config::new()
                .statik(false)
                .probe(library)
                .unwrap_or_else(|error| panic!("Linux subtitle dependency {library}: {error}"));
        }
        return;
    }

    let libass = native_dep_dir("ERIKA_LIBASS_DIR", "libass");
    let freetype = native_dep_dir("ERIKA_FREETYPE_DIR", "freetype");
    let harfbuzz = native_dep_dir("ERIKA_HARFBUZZ_DIR", "harfbuzz");
    let fribidi = native_dep_dir("ERIKA_FRIBIDI_DIR", "fribidi");

    for dir in [&libass, &freetype, &harfbuzz, &fribidi] {
        if !dir.join("lib").exists() {
            panic!(
                "native dependency was not found at {}. Run `cargo run -p xtask -- deps build --all --profile {}` first, or set ERIKA_*_DIR.",
                dir.display(),
                native_profile()
            );
        }
        println!(
            "cargo:rustc-link-search=native={}",
            dir.join("lib").display()
        );
    }

    if target_os.as_deref() == Some("android") {
        for (dir, archive) in [
            (&libass, "libass.a"),
            (&fribidi, "libfribidi.a"),
            (&harfbuzz, "libharfbuzz.a"),
            (&freetype, "libfreetype.a"),
        ] {
            let archive = dir.join("lib").join(archive);
            println!("cargo:rerun-if-changed={}", archive.display());
            if !archive.is_file() {
                panic!(
                    "Android native dependency archive was not found at {}. Run `cargo run -p xtask -- deps build --all --profile {} --target {}` first.",
                    archive.display(),
                    native_profile(),
                    inferred_native_target().unwrap_or_else(|| "android-target".to_string())
                );
            }
        }
    }

    if !libass.join("include/ass/ass.h").exists() && !libass.join("include/ass.h").exists() {
        panic!(
            "libass headers were not found under {}. Run `cargo run -p xtask -- deps build --all --profile {}` first.",
            libass.display(),
            native_profile()
        );
    }

    let linux = target_os.as_deref() == Some("linux")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("ohos");
    for (prefix, library) in [
        (&libass, "ass"),
        (&fribidi, "fribidi"),
        (&harfbuzz, "harfbuzz"),
        (&freetype, "freetype"),
    ] {
        if linux {
            // pkg-config (e.g. PulseAudio) can add /usr/lib before our prefixes.
            // A distinct name prevents accidentally linking a distro archive.
            let archive = prefix.join(format!("lib/lib{library}.a"));
            println!("cargo:rerun-if-changed={}", archive.display());
            let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
            fs::copy(&archive, out.join(format!("liberika_bundled_{library}.a")))
                .unwrap_or_else(|error| panic!("copy bundled {}: {error}", archive.display()));
            println!("cargo:rustc-link-search=native={}", out.display());
            println!("cargo:rustc-link-lib=static=erika_bundled_{library}");
        } else {
            println!("cargo:rustc-link-lib=static={library}");
        }
    }

    if target_os.as_deref() == Some("linux")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("ohos")
    {
        // Fontconfig is the system font-discovery interface, not a bundled
        // rasterizer. Do not emit its transitive -lfreetype: we already linked
        // the bundled FreeType above, and must not select a distro archive.
        let fontconfig = pkg_config::Config::new()
            .cargo_metadata(false)
            .statik(false)
            .probe("fontconfig")
            .expect("Linux subtitles require libfontconfig-dev");
        for path in fontconfig.link_paths {
            println!("cargo:rustc-link-search=native={}", path.display());
        }
        println!("cargo:rustc-link-lib=dylib=fontconfig");
        println!("cargo:rustc-link-lib=dylib=stdc++");
    } else if target_os.as_deref() == Some("windows") {
        println!("cargo:rustc-link-lib=dwrite");
    } else if matches!(target_os.as_deref(), Some("ios" | "tvos" | "macos")) {
        if target_os.as_deref() == Some("macos") {
            println!("cargo:rustc-link-lib=framework=ApplicationServices");
        }
        println!("cargo:rustc-link-lib=framework=CoreText");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
        println!("cargo:rustc-link-lib=framework=CoreGraphics");
        if target_os.as_deref() == Some("macos") {
            println!("cargo:rustc-link-lib=iconv");
        }
    }
}

/// DXBC is independent of the rendering adapter. Embed only complete sets.
fn compile_d3d11_shaders() {
    // A regular Cargo shell need not have the Windows SDK on PATH.
    let fxc = cc::windows_registry::find_tool(&env::var("HOST").unwrap(), "fxc.exe")
        .map(|tool| tool.path().to_owned())
        .unwrap_or_else(|| PathBuf::from("fxc.exe"));
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let dir = PathBuf::from("src/renderer/d3d11");
    let shaders = [
        ("video", "vs_main", "vs_4_0"),
        ("video", "ps_main", "ps_4_0"),
        ("video", "encode_ps_main", "ps_4_0"),
        ("overlay", "overlay_vs_main", "vs_4_0"),
        ("overlay", "overlay_ps_main", "ps_4_0"),
        ("danmaku", "danmaku_vs_main", "vs_4_0"),
        ("danmaku", "danmaku_ps_main", "ps_4_0"),
    ];
    for (source, entry, profile) in shaders {
        let path = dir.join(format!("{source}.hlsl"));
        println!("cargo:rerun-if-changed={}", path.display());
        let result = Command::new(&fxc)
            .args(["/nologo", "/T", profile, "/E", entry, "/Fo"])
            .arg(out.join(format!("{entry}.cso")))
            .arg(&path)
            .status();
        match result {
            Ok(status) if status.success() => (),
            Ok(status) => panic!("D3D11 shader compilation failed for {entry} with {status}"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                println!("cargo:rerun-if-env-changed=PATH");
                return;
            }
            Err(error) => panic!("could not start fxc.exe for {entry}: {error}"),
        }
    }
    println!("cargo:rustc-cfg=erika_d3d11_precompiled");
}

fn compile_android_vulkan_shaders() {
    let shaders = [
        (
            "src/renderer/android_ahb.vert",
            "android_ahb.vert.spv",
            "vertex",
        ),
        (
            "src/renderer/android_ahb.frag",
            "android_ahb.frag.spv",
            "fragment",
        ),
    ];
    let glslc = android_glslc();
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo did not set OUT_DIR"));
    for (source, output, stage) in shaders {
        println!("cargo:rerun-if-changed={source}");
        let output = out_dir.join(output);
        let status = Command::new(&glslc)
            .arg(format!("-fshader-stage={stage}"))
            .arg("--target-env=vulkan1.0")
            .arg("-O")
            .arg(source)
            .arg("-o")
            .arg(&output)
            .status()
            .unwrap_or_else(|error| {
                panic!(
                    "failed to launch Android NDK glslc at {}: {error}",
                    glslc.display()
                )
            });
        if !status.success() {
            panic!("Android Vulkan shader compilation failed for {source} with {status}");
        }
    }
}

fn android_glslc() -> PathBuf {
    let ndk = env::var_os("ANDROID_NDK_HOME")
        .or_else(|| env::var_os("ANDROID_NDK_ROOT"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            panic!(
                "ANDROID_NDK_HOME or ANDROID_NDK_ROOT is required to compile Android Vulkan shaders"
            )
        });
    let host_tag = match (env::consts::OS, env::consts::ARCH) {
        ("windows", _) => "windows-x86_64",
        ("linux", "aarch64") => "linux-aarch64",
        ("linux", _) => "linux-x86_64",
        // The macOS NDK package keeps the historical directory name even
        // though its glslc executable is a universal x86_64/arm64 binary.
        ("macos", _) => "darwin-x86_64",
        (os, arch) => panic!("unsupported Android shader compiler host {os}/{arch}"),
    };
    let executable = if cfg!(windows) { "glslc.exe" } else { "glslc" };
    let path = ndk.join("shader-tools").join(host_tag).join(executable);
    if !path.is_file() {
        panic!(
            "Android NDK glslc was not found at {}; install a complete side-by-side NDK",
            path.display()
        );
    }
    path
}

fn emit_ffmpeg_version_cfg() -> Option<u32> {
    println!("cargo:rustc-check-cfg=cfg(erika_ffmpeg_legacy_channel_layout)");
    let version_header = if use_system_libraries("ERIKA_FFMPEG_DIR") {
        pkg_config::Config::new()
            .cargo_metadata(false)
            .atleast_version("60")
            .probe("libavutil")
            .expect("Linux requires FFmpeg 8 development files (Ubuntu: libavutil-dev)")
            .include_paths
            .into_iter()
            .map(|path| path.join("libavutil/version.h"))
            .find(|path| path.is_file())
            .expect("pkg-config did not provide libavutil/version.h")
    } else {
        ffmpeg_dist_dir().join("include/libavutil/version.h")
    };
    println!("cargo:rerun-if-changed={}", version_header.display());
    let Ok(contents) = fs::read_to_string(&version_header) else {
        return None;
    };
    let major = contents.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        match (parts.next(), parts.next(), parts.next()) {
            (Some("#define"), Some("LIBAVUTIL_VERSION_MAJOR"), Some(value)) => {
                value.parse::<u32>().ok()
            }
            _ => None,
        }
    });
    if matches!(major, Some(value) if value < 57) {
        println!("cargo:rustc-cfg=erika_ffmpeg_legacy_channel_layout");
    }
    major
}

fn use_system_libraries(override_name: &str) -> bool {
    env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("ohos")
        && env::var("ERIKA_USE_SYSTEM_LIBS").as_deref() != Ok("0")
        && env::var_os(override_name).is_none()
}

fn enforce_bundled_ffmpeg_version(version_major: Option<u32>) {
    let target_os = env::var("CARGO_CFG_TARGET_OS").ok();
    if !matches!(target_os.as_deref(), Some("windows" | "android")) {
        return;
    }
    if env::var("ERIKA_ALLOW_LEGACY_FFMPEG").as_deref() == Ok("1") {
        return;
    }
    if matches!(version_major, Some(major) if major >= 60) {
        return;
    }
    panic!(
        "{} native core requires Erika's FFmpeg 8.x dependency bundle (libavutil >= 60), but found {:?}. Run `cargo run -p xtask -- deps build --profile {} --target {}` or set ERIKA_FFMPEG_DIR to that dist.",
        target_os.as_deref().unwrap_or("target"),
        version_major,
        native_profile(),
        inferred_native_target().unwrap_or_else(|| "host".to_string())
    );
}

/// `ffmpeg`, or the folder of the smaller set `ERIKA_FFMPEG_SET` names, as
/// `xtask deps build --ffmpeg` builds it.
fn ffmpeg_dir_name() -> String {
    match env::var("ERIKA_FFMPEG_SET") {
        Ok(set) if !set.is_empty() && set != "full" => {
            format!("ffmpeg-{}", set.replace(',', "-"))
        }
        _ => "ffmpeg".to_string(),
    }
}

fn ffmpeg_dist_dir() -> PathBuf {
    if let Ok(path) = env::var("ERIKA_FFMPEG_DIR") {
        return PathBuf::from(path);
    }
    if let Ok(target) = env::var("ERIKA_NATIVE_TARGET") {
        return workspace_root()
            .join("third_party/dist")
            .join(target)
            .join(native_profile_dir())
            .join(ffmpeg_dir_name());
    }
    native_dist_root()
        .join(native_profile_dir())
        .join(ffmpeg_dir_name())
}

fn native_dep_dir(env_name: &str, name: &str) -> PathBuf {
    if let Ok(path) = env::var(env_name) {
        return PathBuf::from(path);
    }
    if let Ok(target) = env::var("ERIKA_NATIVE_TARGET") {
        return workspace_root()
            .join("third_party/dist")
            .join(target)
            .join(native_profile_dir())
            .join(name);
    }
    native_dist_root().join(native_profile_dir()).join(name)
}

/// The dist directory `xtask deps build` filled for this target: the one
/// named after the target triple when it was built (`--target
/// aarch64-apple-darwin`), else the host build's.
fn native_dist_root() -> PathBuf {
    let dist = workspace_root().join("third_party/dist");
    if let Some(target) = inferred_native_target() {
        return dist.join(target);
    }
    if let Ok(target) = env::var("TARGET") {
        let built = dist.join(target);
        if built.join(native_profile_dir()).is_dir() {
            return built;
        }
    }
    dist
}

fn native_profile() -> String {
    env::var("ERIKA_NATIVE_PROFILE").unwrap_or_else(|_| "lgpl".to_string())
}

/// Rust links the MSVC C runtime statically (`-C target-feature=+crt-static`),
/// so the native libraries must too: `xtask deps build --crt static`.
fn static_crt() -> bool {
    env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && env::var("CARGO_CFG_TARGET_FEATURE")
            .is_ok_and(|features| features.split(',').any(|feature| feature == "crt-static"))
}

/// The dist directory of the profile, which a static C runtime build keeps
/// apart.
fn native_profile_dir() -> String {
    if static_crt() {
        format!("{}-crt-static", native_profile())
    } else {
        native_profile()
    }
}

fn inferred_native_target() -> Option<String> {
    let os = env::var("CARGO_CFG_TARGET_OS").ok()?;
    let arch = env::var("CARGO_CFG_TARGET_ARCH").ok()?;
    match (os.as_str(), arch.as_str()) {
        ("windows", "x86_64") => Some("x86_64-pc-windows-msvc".to_string()),
        ("windows", "aarch64") => Some("aarch64-pc-windows-msvc".to_string()),
        ("android", "aarch64") => Some("aarch64-linux-android".to_string()),
        ("android", "arm") => Some("armv7-linux-androideabi".to_string()),
        ("android", "x86_64") => Some("x86_64-linux-android".to_string()),
        ("android", "x86") => Some("i686-linux-android".to_string()),
        ("ios", _) => Some("ios".to_string()),
        ("tvos", "aarch64") if env::var("CARGO_CFG_TARGET_ABI").as_deref() == Ok("sim") => {
            Some("aarch64-apple-tvos-sim".to_string())
        }
        ("tvos", "aarch64") => Some("aarch64-apple-tvos".to_string()),
        ("tvos", "x86_64") => Some("x86_64-apple-tvos".to_string()),
        _ => None,
    }
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set"))
        .parent()
        .and_then(|path| path.parent())
        .expect("crates/erika has a workspace root")
        .to_path_buf()
}
