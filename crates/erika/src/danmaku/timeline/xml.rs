//! Streaming Bilibili XML import. The reader accepts both a complete file
//! and a fragment containing sibling `<d>` elements. Resolve only XML's
//! built-in entities and numeric references, never an external DTD.

use super::{DanmakuTimeline, TimelineData};
use crate::danmaku::{
    DEFAULT_SOURCE_FONT_SIZE, DanmakuColor, DanmakuItem, DanmakuMode, DanmakuMotion, Result,
    item_duration, mode7,
};
use quick_xml::{
    Reader, XmlVersion,
    escape::resolve_xml_entity,
    events::{BytesStart, Event},
};

impl DanmakuTimeline {
    pub fn from_bilibili_xml(input: &str) -> Result<Self> {
        let mut source = TimelineData::default();
        visit_xml_items(input, |item, motion| source.import(item, motion))?;
        Ok(Self::from_data(source))
    }
}

/// Parse display rows. Use [`DanmakuTimeline::from_bilibili_xml`] to retain
/// optional mode 7 motion timing and paths alongside those rows.
pub fn parse_bilibili_xml(input: &str) -> Result<Vec<DanmakuItem>> {
    let mut items = Vec::new();
    visit_xml_items(input, |item, _| {
        items.push(item);
        Ok(())
    })?;
    Ok(items)
}

fn start_row(tag: &BytesStart<'_>, fallback_id: u64) -> Option<(DanmakuItem, i64)> {
    let p = tag.try_get_attribute("p").ok()??;
    let fields = p
        .decoded_and_normalized_value(XmlVersion::Implicit1_0, tag.decoder())
        .ok()?;
    let mut fields = fields.split(',').map(str::trim);
    let pts = item_duration(fields.next()?.parse().ok()?)?;
    let mode = fields.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    if matches!(mode, 8 | 9) {
        return None;
    }
    let font_size = fields
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_SOURCE_FONT_SIZE);
    let rgb = fields
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0xffffff);
    let date = fields.next();
    let date = if mode == 7 {
        date.and_then(|s| s.parse().ok()).unwrap_or(0)
    } else {
        0
    };
    let id = fields
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(fallback_id);
    Some((
        DanmakuItem {
            id,
            pts,
            text: String::new(),
            mode: DanmakuMode::from_bilibili_mode(mode),
            font_size,
            color: DanmakuColor::from_decimal(rgb),
            opacity: 1.0,
            is_self: false,
            special: None,
        },
        date,
    ))
}

fn visit_xml_items(
    input: &str,
    mut visit: impl FnMut(DanmakuItem, Option<DanmakuMotion>) -> Result<()>,
) -> Result<()> {
    let mut reader = Reader::from_str(input);
    // Some exports are fragments, contain literal ampersands, or omit a
    // closing tag. Keep complete rows and reset on the next opening tag.
    let config = reader.config_mut();
    config.allow_dangling_amp = true;
    config.check_end_names = false;
    config.allow_unmatched_ends = true;
    let mut current = None;
    let mut ordinal = 0;
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Eof => break,
            Event::Start(tag) if tag.name().as_ref() == b"d" => {
                ordinal += 1;
                current = start_row(&tag, ordinal);
            }
            Event::Empty(tag) if tag.name().as_ref() == b"d" => {
                ordinal += 1;
                current = None;
            }
            Event::End(tag) if tag.name().as_ref() == b"d" => {
                let Some((mut item, date)) = current.take() else {
                    continue;
                };
                if item.text.trim().is_empty() {
                    continue;
                }
                let motion = if item.mode == DanmakuMode::Special {
                    let Some((text, mode, special, motion)) =
                        mode7::resolve_mode7(&item.text, date)
                    else {
                        continue;
                    };
                    item.text = text;
                    item.mode = mode;
                    item.special = special;
                    motion
                } else {
                    None
                };
                visit(item, motion)?;
            }
            Event::Text(text) => {
                if let Some((item, _)) = &mut current
                    && let Ok(part) = text.decode()
                {
                    item.text.push_str(&part);
                }
            }
            Event::CData(text) => {
                if let Some((item, _)) = &mut current
                    && let Ok(part) = text.decode()
                {
                    item.text.push_str(&part);
                }
            }
            Event::GeneralRef(entity) => {
                let Some((item, _)) = &mut current else {
                    continue;
                };
                if let Ok(Some(ch)) = entity.resolve_char_ref() {
                    item.text.push(ch);
                } else if let Ok(name) = entity.decode() {
                    if let Some(text) = resolve_xml_entity(&name) {
                        item.text.push_str(text);
                    } else {
                        item.text.push('&');
                        item.text.push_str(&name);
                        item.text.push(';');
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}
