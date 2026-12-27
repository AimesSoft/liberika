//! End-to-end check of the same display sets sampled by the browser tests.
#![cfg(feature = "wgpu")]

use std::time::{Duration, Instant};

use erika::core::{MediaRequest, RendererBackendPreference, TrackKind};
use erika::playback::VideoDecodePreference;
use erika::presenter::{PresenterConfig, PresenterRuntime};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/testdata/subtitle-seek/bitmap.mkv"
);

fn samples(pixels: &[u8]) -> [[u8; 3]; 4] {
    [(44, 144), (84, 144), (200, 66), (240, 66)].map(|(x, y)| {
        let at = 4 * ((2 * y) * 640 + 2 * x);
        pixels[at..at + 3].try_into().unwrap()
    })
}

#[derive(Debug, Clone, Copy)]
enum Picture {
    LowerLeft,
    UpperRight,
    Clear,
}

fn check_picture(presenter: &mut PresenterRuntime, expected: Picture, codec: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut latest = None;
    loop {
        if let Some(pixels) = presenter.capture_frame_rgba(640, 360).unwrap() {
            let rgb = samples(&pixels);
            latest = Some(rgb);
            let [left, left_green, right, right_green] = rgb;
            let black = |c: [u8; 3]| c.iter().all(|&v| v < 12);
            let translucent_green =
                |[r, g, b]: [u8; 3]| r < 12 && (105..=155).contains(&g) && b < 12;
            let matches = match expected {
                Picture::LowerLeft => {
                    left[0] > 220
                        && left[1] < 12
                        && left[2] < 12
                        && translucent_green(left_green)
                        && black(right)
                        && black(right_green)
                }
                Picture::UpperRight => {
                    right[2] > 220
                        && right[0] < 12
                        && right[1] < 12
                        && translucent_green(right_green)
                        && black(left)
                        && black(left_green)
                }
                Picture::Clear => rgb.into_iter().all(black),
            };
            if matches {
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "{codec} expected {expected:?}, sampled {latest:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "requires a graphics adapter with readback"]
fn paused_captures_replace_and_clear_bitmap_subtitles() {
    for backend in [
        #[cfg(target_os = "macos")]
        RendererBackendPreference::PlatformNative,
        RendererBackendPreference::WgpuFallback,
    ] {
        let mut config = PresenterConfig::default();
        config.player.renderer = backend;
        config.player.playback.video_decode = VideoDecodePreference::Software;
        let mut presenter = PresenterRuntime::new(config).unwrap();
        presenter.open(MediaRequest::new(FIXTURE)).unwrap();
        let tracks: Vec<_> = presenter
            .tracks()
            .into_iter()
            .filter(|t| t.kind == TrackKind::Subtitle)
            .collect();
        assert_eq!(tracks.len(), 3);
        presenter.play().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while presenter.capture_frame_rgba(640, 360).unwrap().is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        presenter.pause().unwrap();
        for track in tracks {
            let codec = track.codec.unwrap();
            eprintln!("{backend:?} {codec}");
            presenter.select_subtitle_track(Some(track.id)).unwrap();
            for (seconds, picture) in [
                (64, Picture::LowerLeft),
                (68, Picture::Clear),
                (22, Picture::LowerLeft),
                (40, Picture::Clear),
                (43, Picture::UpperRight),
                (49, Picture::Clear),
                (12, Picture::LowerLeft),
            ] {
                presenter.seek(Duration::from_secs(seconds)).unwrap();
                check_picture(&mut presenter, picture, &codec);
            }
            presenter.select_subtitle_track(None).unwrap();
            check_picture(&mut presenter, Picture::Clear, &codec);
        }
        presenter.stop().unwrap();
    }
}
