//! Stream JSON into the timeline. Borrow field names when they need no
//! unescaping. Only recognized fields of the current row are materialized.
//! The reader skips unrelated metadata even if it contains nested objects.

use super::{DanmakuTimeline, TimelineData};
use crate::danmaku::{
    DEFAULT_SOURCE_FONT_SIZE, DanmakuColor, DanmakuError, DanmakuItem, DanmakuMode, DanmakuMotion,
    Result, item_duration, mode7,
};
use serde::{
    Deserialize, Deserializer,
    de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor},
};
use serde_json::Value;
use std::{borrow::Cow, fmt};

impl DanmakuTimeline {
    pub fn from_json(input: &str) -> Result<Self> {
        let input = input.trim_start_matches('\u{feff}');
        let mut reader = serde_json::Deserializer::from_str(input);
        let source = reader
            .deserialize_any(Comments { root: true })
            .and_then(|rows| {
                reader.end()?;
                rows.0
                    .ok_or_else(|| de::Error::custom("missing comment array"))
            })
            .map_err(|error| match error.classify() {
                serde_json::error::Category::Data => DanmakuError::InvalidField(
                    if input.trim_start().starts_with('{') {
                        "comments"
                    } else {
                        "json root"
                    }
                    .to_string(),
                ),
                _ => DanmakuError::Parse(error.to_string()),
            })?;
        Ok(Self::from_data(source))
    }

    pub fn from_json_lines(input: &str) -> Result<Self> {
        let mut source = TimelineData::default();
        for (line_index, line) in input.trim_start_matches('\u{feff}').lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let value: Row = serde_json::from_str(line).map_err(|error| {
                DanmakuError::Parse(format!("line {}: {error}", line_index + 1))
            })?;
            if let Some((item, motion)) = value.resolve(source.items.len() as u64 + 1) {
                source.import(item, motion)?;
            }
        }
        Ok(Self::from_data(source))
    }
}

struct Comments {
    root: bool,
}
#[derive(Default)]
struct Rows(Option<TimelineData>);

// A scalar instead of a row is skipped. A malformed container alias may
// still be superseded by a higher priority one later in the same object.
macro_rules! ignore_scalars {
    () => {
        fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
            Ok(Default::default())
        }
        fn visit_bool<E>(self, _: bool) -> std::result::Result<Self::Value, E> {
            Ok(Default::default())
        }
        fn visit_i64<E>(self, _: i64) -> std::result::Result<Self::Value, E> {
            Ok(Default::default())
        }
        fn visit_u64<E>(self, _: u64) -> std::result::Result<Self::Value, E> {
            Ok(Default::default())
        }
        fn visit_f64<E>(self, _: f64) -> std::result::Result<Self::Value, E> {
            Ok(Default::default())
        }
        fn visit_str<E>(self, _: &str) -> std::result::Result<Self::Value, E> {
            Ok(Default::default())
        }
    };
}

impl<'de> Deserialize<'de> for Rows {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        de.deserialize_any(Comments { root: false })
    }
}

impl<'de> Visitor<'de> for Comments {
    type Value = Rows;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of comments or an object containing one")
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut rows: S) -> std::result::Result<Rows, S::Error> {
        let mut source = TimelineData::default();
        let mut ordinal = 0u64;
        while let Some(value) = rows.next_element::<Row>()? {
            ordinal += 1;
            if let Some((item, motion)) = value.resolve(ordinal) {
                source.import(item, motion).map_err(de::Error::custom)?;
            }
        }
        Ok(Rows(Some(source)))
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<Rows, M::Error> {
        if !self.root {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            return Ok(Rows(None));
        }
        // Preserve the comments > danmaku > items precedence even when the
        // producer emits aliases in a different order.
        let mut chosen = 0;
        let mut rows = Rows(None);
        while let Some(key) = map.next_key::<String>()? {
            let rank = match key.as_str() {
                "comments" => 3,
                "danmaku" => 2,
                "items" => 1,
                _ => 0,
            };
            if rank > 0 && rank >= chosen {
                rows = map.next_value()?;
                chosen = rank;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(rows)
    }

    ignore_scalars!();
}

#[derive(Deserialize)]
struct Name<'a>(#[serde(borrow)] Cow<'a, str>);

#[derive(Default)]
struct Field {
    priority: u8,
    value: Value,
}

impl Field {
    fn number(&self) -> Option<f64> {
        match &self.value {
            Value::Number(v) => v.as_f64(),
            Value::String(v) => v.parse().ok(),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Row {
    content: Field,
    kind: Field,
    code: Field,
    pts: Field,
    color: Field,
    id: Field,
    date: Field,
    size: Field,
    opacity: Field,
    is_self: Field,
}

struct RowVisitor;

impl<'de> Deserialize<'de> for Row {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        de.deserialize_any(RowVisitor)
    }
}

impl<'de> Visitor<'de> for RowVisitor {
    type Value = Row;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a danmaku comment")
    }

    ignore_scalars!();

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<Row, S::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Row::default())
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<Row, M::Error> {
        let mut row = Row::default();
        while let Some(Name(key)) = map.next_key()? {
            // Several exporters emit both names. Resolve priorities in the
            // same order as the original object lookup, regardless of order.
            let (slot, priority) = match key.as_ref() {
                "content" => (&mut row.content, 3),
                "text" => (&mut row.content, 2),
                "c" => (&mut row.content, 1),
                "type" => (&mut row.kind, 3),
                "mode" => (&mut row.kind, 2),
                "y" => (&mut row.kind, 1),
                "type_code" => (&mut row.code, 2),
                "mode_code" => (&mut row.code, 1),
                "time" => (&mut row.pts, 2),
                "t" => (&mut row.pts, 1),
                "color" => (&mut row.color, 2),
                "r" => (&mut row.color, 1),
                "id" => (&mut row.id, 1),
                "date" => (&mut row.date, 4),
                "ctime" => (&mut row.date, 3),
                "timestamp" => (&mut row.date, 2),
                "send_time" => (&mut row.date, 1),
                "font_size" => (&mut row.size, 4),
                "fontSize" => (&mut row.size, 3),
                "size" => (&mut row.size, 2),
                "s" => (&mut row.size, 1),
                "opacity" => (&mut row.opacity, 3),
                "alpha" => (&mut row.opacity, 2),
                "a" => (&mut row.opacity, 1),
                "is_me" => (&mut row.is_self, 4),
                "isMe" => (&mut row.is_self, 3),
                "self" => (&mut row.is_self, 2),
                "mine" => (&mut row.is_self, 1),
                _ => {
                    map.next_value::<IgnoredAny>()?;
                    continue;
                }
            };
            if priority >= slot.priority {
                slot.priority = priority;
                slot.value = map.next_value()?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(row)
    }
}

impl Row {
    fn resolve(self, fallback_id: u64) -> Option<(DanmakuItem, Option<DanmakuMotion>)> {
        let mode = match &self.kind.value {
            Value::String(name) => match name.trim() {
                "8" | "9" => return None,
                _ => DanmakuMode::from_text(name),
            },
            kind => {
                let code = kind.as_f64().or_else(|| self.code.number()).unwrap_or(1.0) as u32;
                if matches!(code, 8 | 9) {
                    return None;
                }
                DanmakuMode::from_bilibili_mode(code)
            }
        };
        let pts = item_duration(self.pts.number().unwrap_or(0.0))?;
        let (text, special, motion) = if mode == DanmakuMode::Special {
            let date = self.date.number().unwrap_or(0.0) as i64;
            let (text, special, motion) = match self.content.value {
                Value::Array(values) => mode7::parse_mode7_values(&values, date),
                Value::String(raw) => mode7::parse_mode7_json(&raw, date),
                _ => None,
            }?;
            (text, Some(special), motion)
        } else {
            let text = match self.content.value {
                Value::String(text) => text,
                Value::Number(number) => number.to_string(),
                _ => return None,
            };
            (text, None, None)
        };
        let id = match self.id.value {
            Value::String(id) => id.parse().ok(),
            id => id.as_u64(),
        }
        .unwrap_or(fallback_id);
        let is_self = match self.is_self.value {
            Value::Bool(flag) => flag,
            Value::Number(n) => n.as_u64().unwrap_or(0) != 0,
            Value::String(text) => matches!(text.as_str(), "true" | "1" | "yes"),
            _ => false,
        };
        Some((
            DanmakuItem {
                id,
                pts,
                text,
                mode,
                font_size: self
                    .size
                    .number()
                    .map_or(DEFAULT_SOURCE_FONT_SIZE, |v| v as f32),
                color: parse_color_value(&self.color.value).unwrap_or(DanmakuColor::WHITE),
                opacity: self.opacity.number().unwrap_or(1.0) as f32,
                is_self,
                special,
            },
            motion,
        ))
    }
}

fn parse_color_value(value: &Value) -> Option<DanmakuColor> {
    match value {
        Value::Number(value) => value
            .as_u64()
            .map(|value| DanmakuColor::from_decimal(value as u32)),
        Value::String(value) => parse_color_string(value),
        _ => None,
    }
}

fn parse_color_string(value: &str) -> Option<DanmakuColor> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#') {
        let hex = hex.strip_prefix("0x").unwrap_or(hex);
        let rgb = u32::from_str_radix(hex, 16).ok()?;
        return Some(DanmakuColor::from_decimal(rgb));
    }
    if let Some(inner) = value.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        let parts = inner
            .split(',')
            .map(|part| part.trim().parse::<u8>().ok())
            .collect::<Option<Vec<_>>>()?;
        if parts.len() >= 3 {
            return Some(DanmakuColor::rgb_u8(parts[0], parts[1], parts[2]));
        }
    }
    value.parse::<u32>().ok().map(DanmakuColor::from_decimal)
}
