//! Bilibili advanced comments. The lifetime and opacity ramp are independent
//! of the movement interval. Convert a path to viewport pixels once per layout.

use super::{DanmakuMode, DanmakuSpecial, DanmakuViewport};
use serde_json::Value;
use std::time::Duration;

/// Optional timing and polyline data carried by an imported mode 7 row.
/// Coordinates remain in the original player's space. An empty path means
/// the endpoints in [`DanmakuSpecial`] describe a straight line.
#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuMotion {
    pub delay: Duration,
    pub duration: Duration,
    pub quadratic_ease_out: bool,
    pub path: Vec<[f64; 2]>,
}

/// Bilibili player sizes used as the coordinate space of mode 7 comments.
/// The old player was 545x388 before 2013-11-10; newer comments use 862x568.
const MODE7_BASE_OLD: (f64, f64) = (545.0, 388.0);
const MODE7_BASE_NEW: (f64, f64) = (862.0, 568.0);
pub(super) const MODE7_HISTORICAL_CUTOFF_DATE: i64 = 1_384_099_200;
/// Mode 7 durations come from untrusted XML/JSON. Cap them at the same upper
/// bound as `scroll_duration_seconds` so a single comment cannot widen the
/// frame look-behind window (shared by every item) without bound.
pub(super) const MODE7_MIN_DURATION_SECONDS: f64 = 0.1;
pub(super) const MODE7_MAX_DURATION_SECONDS: f64 = 60.0;

/// Legacy XML uses `/n`. JSON may contain escaped, double-escaped, or
/// Windows line endings. Normalize only mode 7 so URLs in normal comments
/// keep their original text.
fn mode7_text(text: &str) -> String {
    if !text.contains(['/', '\\', '\r']) {
        return text.to_owned();
    }
    text.replace("/n", "\n")
        .replace("\\r\\n", "\n")
        .replace("\\n", "\n")
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

type Resolved = (
    String,
    DanmakuMode,
    Option<DanmakuSpecial>,
    Option<DanmakuMotion>,
);

/// Resolve a mode 7 payload into display text, an effective mode and its
/// animation data. Returns `None` when the item cannot be rendered at all.
///
/// A plain (non-JSON) mode 7 comment degrades to a fixed top comment, matching
/// the behaviour of desktop players.
pub(super) fn resolve_mode7(text: &str, source_date: i64) -> Option<Resolved> {
    if !text.trim_start().starts_with('[') {
        return Some((mode7_text(text), DanmakuMode::Top, None, None));
    }
    let (text, special, motion) = parse_mode7_json(text, source_date)?;
    Some((text, DanmakuMode::Special, Some(special), motion))
}

/// Parse the JSON array carried by a mode 7 comment.
///
/// Three shapes exist in the wild:
///
/// - new (>=9 elements): `[x1,y1,"a-b",dur,text,zRot,yRot,x2,y2,...]`
/// - old (7 elements):   `[x1,y1,"a-b",dur,text,x2,y2]`
/// - old (5 elements):   `[x1,y1,"a-b",dur,text]` (no movement)
///
/// Numbers may also arrive as strings, e.g. `"50"`.
pub(super) fn parse_mode7_json(
    raw: &str,
    source_date: i64,
) -> Option<(String, DanmakuSpecial, Option<DanmakuMotion>)> {
    let values: Vec<Value> = serde_json::from_str(raw.trim()).ok()?;
    parse_mode7_values(&values, source_date)
}

pub(super) fn parse_mode7_values(
    values: &[Value],
    source_date: i64,
) -> Option<(String, DanmakuSpecial, Option<DanmakuMotion>)> {
    if values.len() < 5 {
        return None;
    }
    fn number(value: &Value) -> Option<f64> {
        let parsed = match value {
            Value::Number(number) => number.as_f64(),
            Value::String(text) => text.trim().parse().ok(),
            _ => None,
        };
        // Numeric strings such as "NaN", "inf" and "1e400" parse successfully
        // but would poison coordinates and the shared frame window.
        parsed.filter(|value| value.is_finite())
    }
    let x1 = number(values.first()?)?;
    let y1 = number(values.get(1)?)?;
    let (alpha_from, alpha_to) = parse_mode7_alpha(values.get(2)?)?;
    let duration_seconds = number(values.get(3)?)?;
    let text = mode7_text(values.get(4)?.as_str()?);
    if text.trim().is_empty() {
        return None;
    }
    let (z_rotate_deg, x2, y2) = if values.len() >= 9 {
        (
            number(values.get(5)?).unwrap_or(0.0),
            number(values.get(7)?)?,
            number(values.get(8)?)?,
        )
    } else if values.len() >= 7 {
        (0.0, number(values.get(5)?)?, number(values.get(6)?)?)
    } else {
        (0.0, x1, y1)
    };
    let special = sanitize_mode7_special(DanmakuSpecial {
        x1,
        y1,
        x2,
        y2,
        alpha_from,
        alpha_to,
        duration_seconds,
        z_rotate: (z_rotate_deg as f32).to_radians(),
        source_date,
    })?;
    let milliseconds = |i: usize| {
        let value = number(values.get(i)?)?;
        Duration::try_from_secs_f64(value / 1000.0).ok()
    };
    let motion_duration = milliseconds(9);
    let delay = milliseconds(10).unwrap_or_default();
    let quadratic_ease_out = values.get(13).and_then(number) == Some(0.0);
    let path = values
        .get(14)
        .and_then(Value::as_str)
        .and_then(parse_path)
        .unwrap_or_default();
    let motion =
        (motion_duration.is_some() || !delay.is_zero() || quadratic_ease_out || !path.is_empty())
            .then(|| DanmakuMotion {
                delay,
                duration: motion_duration
                    .unwrap_or_else(|| Duration::from_secs_f64(special.duration_seconds)),
                quadratic_ease_out,
                path,
            });
    Some((text, special, motion))
}

/// Bilibili paths use an absolute move followed by absolute line segments.
/// Reject the entire path on malformed data so a partial parse cannot
/// teleport an item. The ordinary endpoints remain available as fallback.
fn parse_path(raw: &str) -> Option<Vec<[f64; 2]>> {
    let raw = raw.trim().strip_prefix('M')?;
    let mut points = Vec::new();
    for pair in raw.split('L') {
        let pair = pair.trim();
        let (x, y) = pair
            .split_once(',')
            .or_else(|| pair.split_once(char::is_whitespace))?;
        let point = [x.trim().parse::<f64>().ok()?, y.trim().parse::<f64>().ok()?];
        if point.iter().any(|v| !v.is_finite()) {
            return None;
        }
        if points.last() != Some(&point) {
            points.push(point);
        }
    }
    (points.len() >= 2).then_some(points)
}

/// Alpha field of a mode 7 array, e.g. `"0.1-1.00"`.
pub(super) fn parse_mode7_alpha(value: &Value) -> Option<(f32, f32)> {
    let (from, to) = match value {
        Value::String(text) => {
            let text = text.trim();
            if let Ok(alpha) = text.parse::<f32>() {
                (alpha, alpha)
            } else {
                let (from, to) = text.split_once('-')?;
                (
                    from.trim().parse::<f32>().ok()?,
                    to.trim().parse::<f32>().ok()?,
                )
            }
        }
        Value::Number(number) => {
            let alpha = number.as_f64()? as f32;
            (alpha, alpha)
        }
        _ => return None,
    };
    (from.is_finite() && to.is_finite()).then_some((from, to))
}

/// Reject non-finite animation values and cap the lifetime. Payloads may also
/// be built by callers through the public `DanmakuSpecial` fields, so the
/// layout applies this too: the frame look-behind window is shared by every
/// item and would otherwise grow with one malformed duration.
pub(super) fn sanitize_mode7_special(mut special: DanmakuSpecial) -> Option<DanmakuSpecial> {
    let finite = [
        special.x1,
        special.y1,
        special.x2,
        special.y2,
        special.duration_seconds,
    ]
    .iter()
    .all(|value| value.is_finite())
        && special.alpha_from.is_finite()
        && special.alpha_to.is_finite()
        && special.z_rotate.is_finite();
    if !finite {
        return None;
    }
    special.duration_seconds = special
        .duration_seconds
        .clamp(MODE7_MIN_DURATION_SECONDS, MODE7_MAX_DURATION_SECONDS);
    Some(special)
}

/// Map mode 7 source coordinates onto the current viewport.
///
/// When every coordinate is a fraction in `[0, 1]` the source used normalized
/// coordinates and is scaled by the viewport directly. Otherwise the values
/// are absolute pixels in one of the historical player sizes, chosen by the
/// comment's date.
pub(super) fn scale_special_to_viewport(
    special: &DanmakuSpecial,
    viewport_width: u32,
    viewport_height: u32,
) -> DanmakuSpecial {
    let mut scaled = special.clone();
    let normalized = [scaled.x1, scaled.y1, scaled.x2, scaled.y2]
        .iter()
        .all(|&value| (0.0..=1.0).contains(&value));
    let (sx, sy) = coordinate_scale(
        viewport_width,
        viewport_height,
        special.source_date,
        normalized,
    );
    scaled.x1 *= sx;
    scaled.x2 *= sx;
    scaled.y1 *= sy;
    scaled.y2 *= sy;
    scaled
}

fn coordinate_scale(
    viewport_width: u32,
    viewport_height: u32,
    date: i64,
    normalized: bool,
) -> (f64, f64) {
    let width = viewport_width.max(1) as f64;
    let height = viewport_height.max(1) as f64;
    if normalized {
        (width, height)
    } else if date < MODE7_HISTORICAL_CUTOFF_DATE {
        (width / MODE7_BASE_OLD.0, height / MODE7_BASE_OLD.1)
    } else {
        (width / MODE7_BASE_NEW.0, height / MODE7_BASE_NEW.1)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Vertex {
    x: f64,
    y: f64,
    distance: f64,
}

/// Only mode 7 rows own one of these. All points and distances are resolved
/// once in pixel space. A frame query (including a seek) needs no cursor.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PreparedAnimation {
    pub(super) base: DanmakuSpecial,
    pub(super) start: Duration,
    duration: Duration,
    delay: Duration,
    movement: Duration,
    ease_out: bool,
    path: Box<[Vertex]>,
}

impl PreparedAnimation {
    pub(super) fn new(
        start: Duration,
        special: &DanmakuSpecial,
        motion: Option<&DanmakuMotion>,
        viewport: DanmakuViewport,
    ) -> Option<Box<Self>> {
        let special = sanitize_mode7_special(special.clone())?;
        let base = scale_special_to_viewport(&special, viewport.width, viewport.height);
        // The renderer consumes f32 rects. Even finite source coordinates
        // may overflow after viewport scaling or conversion to f32.
        if ![base.x1, base.y1, base.x2, base.y2]
            .into_iter()
            .all(representable)
        {
            return None;
        }
        let path = motion
            .and_then(|m| prepare_path(&m.path, base.source_date, viewport))
            .unwrap_or_default();
        let duration = Duration::from_secs_f64(base.duration_seconds);
        Some(Box::new(Self {
            start,
            duration,
            delay: motion.map_or(Duration::ZERO, |m| m.delay),
            movement: motion.map_or(duration, |m| m.duration),
            ease_out: motion.is_some_and(|m| m.quadratic_ease_out),
            path,
            base,
        }))
    }

    // Subtract PTS before converting to floating point. This keeps an
    // instantaneous move and the exclusive end exact at fractional times.
    pub(super) fn sample(&self, now: Duration) -> Option<(f64, f64, f32)> {
        let elapsed = now.checked_sub(self.start)?;
        if elapsed >= self.duration {
            return None;
        }
        let base = &self.base;
        let lifetime = elapsed.div_duration_f64(self.duration);
        let alpha = (f64::from(base.alpha_from) * (1.0 - lifetime)
            + f64::from(base.alpha_to) * lifetime)
            .clamp(0.0, 1.0) as f32;
        let progress = match elapsed.checked_sub(self.delay) {
            None => 0.0,
            Some(t) if t >= self.movement => 1.0,
            Some(t) => t.div_duration_f64(self.movement),
        };

        Some(if let Some(end) = self.path.last() {
            // Keep speed constant through corners, even if the viewport's
            // aspect ratio differs from that of the source player.
            let target = end.distance * progress;
            let i = self.path.partition_point(|p| p.distance < target).max(1);
            let a = &self.path[i - 1];
            let b = &self.path[i];
            let fraction = (target - a.distance) / (b.distance - a.distance);
            (lerp(a.x, b.x, fraction), lerp(a.y, b.y, fraction), alpha)
        } else {
            let fraction = if self.ease_out {
                progress * (2.0 - progress)
            } else {
                progress
            };
            (
                lerp(base.x1, base.x2, fraction),
                lerp(base.y1, base.y2, fraction),
                alpha,
            )
        })
    }
}

fn lerp(start: f64, end: f64, t: f64) -> f64 {
    start * (1.0 - t) + end * t
}

fn representable(value: f64) -> bool {
    (value as f32).is_finite()
}

fn prepare_path(
    points: &[[f64; 2]],
    date: i64,
    viewport: DanmakuViewport,
) -> Option<Box<[Vertex]>> {
    if points.len() < 2 {
        return None;
    }
    let normalized = points.iter().flatten().all(|v| (0.0..=1.0).contains(v));
    let (sx, sy) = coordinate_scale(viewport.width, viewport.height, date, normalized);
    let mut path = Vec::<Vertex>::with_capacity(points.len());
    let mut distance = 0.0;
    for &[x, y] in points {
        let (x, y) = (x * sx, y * sy);
        if !representable(x) || !representable(y) {
            return None;
        }
        if let Some(prev) = path.last() {
            distance += (x - prev.x).hypot(y - prev.y);
            if distance <= prev.distance {
                continue;
            }
        }
        path.push(Vertex { x, y, distance });
    }
    (path.len() >= 2).then(|| path.into_boxed_slice())
}

#[cfg(test)]
mod tests;
