use crate::support::str_at;
use pulldown_cmark::{Alignment, CodeBlockKind, Event as MdEvent, Options, Parser, Tag, TagEnd};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

#[path = "formatting/math.rs"]
mod math;
use math::unicode_math;

pub(super) fn clean_inline(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
// None preserves the v0.32.0 header exactly for chunk partitioning.
pub(super) fn sender_line(from: &Value, limit: Option<usize>) -> String {
    let legacy = limit.is_none();
    let clean = if legacy { clean_inline } else { safe_inline };
    let host = str_at(from, "host_name")
        .map(clean)
        .map(|mut host| {
            if host.len() > 6 && host.to_ascii_lowercase().ends_with(".local") {
                host.truncate(host.len() - 6);
            }
            host
        })
        .filter(|host| {
            // Admit both configured labels (64 Unicode scalars) and OS
            // names (up to 255 bytes), not arbitrary multi-part metadata.
            !host.is_empty()
                && (legacy || host.len() <= 64 * char::MAX.len_utf8())
                && !["hub", "local", "mac"]
                    .iter()
                    .any(|placeholder| host.eq_ignore_ascii_case(placeholder))
        });
    let compact = |text: String| match limit {
        Some(limit) => shorten(&text, limit.min(56)),
        None => text,
    };
    let with_host = |label: &str, separator: &str, host: &str| {
        let Some(limit) = limit else {
            return format!("{label}{separator}{host}");
        };
        let remaining =
            limit.saturating_sub(host.encode_utf16().count() + separator.encode_utf16().count());
        if remaining == 0 {
            host.to_owned()
        } else {
            format!("{}{separator}{host}", shorten(label, remaining))
        }
    };
    if let Some(title) = str_at(from, "title")
        .map(clean)
        .filter(|s| legacy || !s.is_empty())
    {
        let Some(host) = host else {
            return compact(title);
        };
        if !title.contains(&host) {
            return with_host(&compact(title), " · ", &host);
        }
        let label = compact(title);
        return if label.contains(&host) { label } else { host };
    }
    let inline = |key| {
        str_at(from, key)
            .map(clean)
            .map(compact)
            .filter(|s| !s.is_empty())
    };
    let label = match (inline("harness"), host, inline("user")) {
        (Some(h), Some(host), _) => return with_host(&h, "@", &host),
        (Some(h), None, Some(u)) => format!("{u} ({h})"),
        (Some(h), None, None) => h,
        (None, Some(host), Some(u)) => return with_host(&u, "@", &host),
        (None, None, Some(u)) => u,
        // Only here did the legacy sender omit a host in favor of a
        // possibly shorter listener ID or "sender". Use all physical space.
        (None, Some(host), None) if !legacy => host,
        _ if legacy => str_at(from, "listener_id")
            .map(clean_inline)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "sender".into()),
        _ => "Sender".into(),
    };
    match limit {
        Some(limit) => shorten(&label, limit),
        None => label,
    }
}

pub(super) fn safe_inline(text: &str) -> String {
    let mut clean = clean_inline(text);
    clean.retain(|c| {
        !c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    });
    clean.trim().to_owned()
}

pub(super) fn shorten(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let mut units = 0;
    for (offset, c) in text.char_indices() {
        units += c.len_utf16();
        if units >= limit && (units > limit || offset + c.len_utf8() < text.len()) {
            return format!("{}…", text[..offset].trim_end());
        }
    }
    text.into()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EntityKind {
    Bold,
    Italic,
    Strikethrough,
    Code,
    Pre { language: Option<String> },
    Blockquote,
    TextLink { url: Arc<str> },
}

impl EntityKind {
    fn exclusive(&self) -> bool {
        matches!(self, Self::Code | Self::Pre { .. })
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Bold => "bold",
            Self::Italic => "italic",
            Self::Strikethrough => "strikethrough",
            Self::Code => "code",
            Self::Pre { .. } => "pre",
            Self::Blockquote => "blockquote",
            Self::TextLink { .. } => "text_link",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MessageEntity {
    kind: EntityKind,
    pub(super) offset: usize,
    pub(super) length: usize,
}

impl MessageEntity {
    fn end(&self) -> usize {
        self.offset + self.length
    }

    pub(super) fn wire(&self) -> Value {
        let mut value = json!({"type":self.kind.name(),"offset":self.offset,"length":self.length});
        match &self.kind {
            EntityKind::Pre {
                language: Some(language),
            } => value["language"] = json!(language),
            EntityKind::TextLink { url } => value["url"] = json!(url.as_ref()),
            _ => {}
        }
        value
    }
}

fn sort_entities(entities: &mut Vec<MessageEntity>) {
    entities.sort_by_key(|e| (e.offset, Reverse(e.length)));
    let mut seen = HashSet::new();
    entities.retain(|e| e.length > 0 && seen.insert((e.kind.name(), e.offset, e.length)));
}

fn exclusive_entities(entities: Vec<MessageEntity>) -> Option<Vec<MessageEntity>> {
    let (mut exclusive, rest): (Vec<_>, Vec<_>) =
        entities.into_iter().partition(|e| e.kind.exclusive());
    exclusive.sort_by_key(|e| (e.offset, Reverse(e.length)));
    let mut end = 0;
    exclusive.retain_mut(|e| {
        let start = e.offset.max(end);
        if start >= e.end() {
            return false;
        }
        end = e.end();
        e.offset = start;
        e.length = end - start;
        true
    });
    let mut projected = Vec::new();
    for e in rest {
        let end = e.end();
        let mut start = e.offset;
        for cut in &exclusive[exclusive.partition_point(|cut| cut.end() <= start)..] {
            if cut.offset >= end {
                break;
            }
            if projected.len() >= 65_536 {
                return None;
            }
            if cut.offset > start {
                projected.push(MessageEntity {
                    kind: e.kind.clone(),
                    offset: start,
                    length: cut.offset - start,
                });
            }
            start = cut.end();
        }
        if end > start {
            projected.push(MessageEntity {
                kind: e.kind,
                offset: start,
                length: end - start,
            });
        }
    }
    projected.extend(exclusive);
    sort_entities(&mut projected);
    Some(projected)
}

fn text_chunks(mut rest: &str, prefer_lines: bool) -> impl Iterator<Item = (&str, usize)> {
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut units = 0;
        let mut newline = None;
        for (offset, c) in rest.char_indices() {
            let width = c.len_utf16();
            if units + width > 4096 {
                let (end, units) = newline.unwrap_or((offset, units));
                let (chunk, next) = rest.split_at(end);
                rest = next;
                return Some((chunk, units));
            }
            units += width;
            if prefer_lines && c == '\n' && units >= 2048 {
                newline = Some((offset + 1, units));
            }
        }
        Some((std::mem::take(&mut rest), units))
    })
}

pub(super) fn plain_chunks(text: &str) -> impl Iterator<Item = &str> {
    text_chunks(text, false)
        .map(|(chunk, _)| chunk)
        .filter(|chunk| !chunk.trim().is_empty())
}

pub(super) fn message_chunks<'a>(
    text: &'a str,
    entities: &'a [MessageEntity],
) -> impl Iterator<Item = (&'a str, Vec<MessageEntity>, usize)> {
    let mut start = 0;
    let mut upcoming = entities.iter().peekable();
    let mut active = Vec::new();
    text_chunks(text, true).filter_map(move |(chunk, units)| {
        let end = start + units;
        while let Some(entity) = upcoming.next_if(|e| e.offset < end) {
            active.push(entity);
        }
        let projected = (!chunk.trim().is_empty()).then(|| {
            let mut projected = active
                .iter()
                .map(|e| {
                    let left = e.offset.max(start);
                    MessageEntity {
                        kind: e.kind.clone(),
                        offset: left - start,
                        length: e.end().min(end) - left,
                    }
                })
                .collect();
            sort_entities(&mut projected);
            (chunk, projected, start)
        });
        active.retain(|e| e.end() > end);
        start = end;
        projected
    })
}

#[derive(Default)]
struct Markdown {
    text: String,
    units: usize,
    entities: Vec<MessageEntity>,
    breaks: usize,
    spans: Vec<(usize, Option<EntityKind>)>,
    lists: Vec<Option<u64>>,
    quote_depth: usize,
    link_bytes: usize,
}

impl Markdown {
    fn append(&mut self, text: &str) {
        self.units += text.chars().map(char::len_utf16).sum::<usize>();
        self.text.push_str(text);
    }

    fn flush_breaks(&mut self) {
        let missing = std::mem::take(&mut self.breaks)
            .saturating_sub(self.text.bytes().rev().take_while(|&b| b == b'\n').count());
        self.append(if missing == 2 {
            "\n\n"
        } else if missing == 1 {
            "\n"
        } else {
            ""
        });
    }

    fn separate(&mut self, lines: usize) {
        self.breaks = self.breaks.max(lines);
    }

    fn write(&mut self, text: &str) {
        if !text.is_empty() {
            self.flush_breaks();
            self.append(text);
        }
    }

    fn open(&mut self, kind: Option<EntityKind>) {
        self.flush_breaks();
        self.spans.push((self.units, kind));
    }

    fn close(&mut self) {
        if let Some((offset, Some(kind))) = self.spans.pop() {
            self.entity(offset, kind);
        }
    }

    fn entity(&mut self, offset: usize, kind: EntityKind) {
        if self.units > offset {
            self.entities.push(MessageEntity {
                kind,
                offset,
                length: self.units - offset,
            });
        }
    }

    fn styled(&mut self, text: &str, kind: EntityKind) {
        if !text.is_empty() {
            self.flush_breaks();
            let offset = self.units;
            self.append(text);
            self.entity(offset, kind);
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        use EntityKind::*;
        match tag {
            Tag::Heading { .. } => {
                self.separate(2);
                self.open(Some(Bold));
            }
            Tag::Strong => self.open(Some(Bold)),
            Tag::Emphasis => self.open(Some(Italic)),
            Tag::Strikethrough => self.open(Some(Strikethrough)),
            Tag::Link { dest_url, .. } => {
                // A single reference definition can be expanded many times.
                self.link_bytes = self.link_bytes.saturating_add(dest_url.len());
                let link = (dest_url.len() <= 4096 && self.link_bytes <= 256 * 1024)
                    .then(|| url::Url::parse(&dest_url).ok())
                    .flatten()
                    .filter(|url| matches!(url.scheme(), "http" | "https" | "tg" | "mailto"))
                    .map(|_| TextLink {
                        url: Arc::from(dest_url.as_ref()),
                    });
                self.open(link)
            }
            Tag::CodeBlock(kind) => {
                self.separate(2);
                let language = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .map(|lang| {
                            lang.chars()
                                .filter(|c| c.is_ascii_alphanumeric() || "_+.#-".contains(*c))
                                .take(32)
                                .collect::<String>()
                        })
                        .filter(|lang| !lang.is_empty()),
                    CodeBlockKind::Indented => None,
                };
                self.open(Some(Pre { language }));
            }
            Tag::BlockQuote(_) => {
                if self.quote_depth == 0 {
                    self.separate(2);
                    self.open(Some(Blockquote));
                }
                self.quote_depth += 1;
            }
            Tag::List(start) => {
                self.separate(if self.lists.is_empty() { 2 } else { 1 });
                self.lists.push(start);
            }
            Tag::Item => {
                self.separate(1);
                self.flush_breaks();
                let depth = self.lists.len().saturating_sub(1).min(64);
                self.append(&"  ".repeat(depth));
                if let Some(Some(number)) = self.lists.last_mut() {
                    let marker = format!("{number}. ");
                    *number = number.saturating_add(1);
                    self.append(&marker);
                } else {
                    self.append("• ");
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.separate(2),
            TagEnd::Heading(_) | TagEnd::CodeBlock => {
                self.close();
                self.separate(2);
            }
            TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough | TagEnd::Link => {
                self.close()
            }
            TagEnd::BlockQuote(_) => {
                self.quote_depth -= 1;
                if self.quote_depth == 0 {
                    self.close();
                    self.separate(2);
                }
            }
            TagEnd::List(_) => {
                self.lists.pop();
                self.separate(if self.lists.is_empty() { 2 } else { 1 });
            }
            TagEnd::Item => self.separate(1),
            _ => {}
        }
    }
}

const RENDER_LIMIT: usize = 8 * 1024 * 1024;
fn monospace_table<'a>(
    alignments: &[Alignment],
    events: impl Iterator<Item = MdEvent<'a>>,
) -> Option<String> {
    let mut cells = 0;
    let mut widths = vec![0; alignments.len()];
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut cell = String::new();
    for event in events {
        match event {
            MdEvent::End(TagEnd::TableHead | TagEnd::TableRow) => {
                rows.push(std::mem::take(&mut row))
            }
            MdEvent::End(TagEnd::TableCell) => {
                cells += 1;
                if cells > 65_536 {
                    return None;
                }
                let text = std::mem::take(&mut cell);
                if let Some(width) = widths.get_mut(row.len()) {
                    let columns = text.width();
                    *width = (*width).max(columns);
                    row.push((text, columns));
                }
            }
            MdEvent::Text(text)
            | MdEvent::Code(text)
            | MdEvent::Html(text)
            | MdEvent::InlineHtml(text) => cell.extend(text.chars().map(|c| {
                if c.is_whitespace() && c != ' ' {
                    ' '
                } else {
                    c
                }
            })),
            MdEvent::InlineMath(source) | MdEvent::DisplayMath(source) => {
                let math = unicode_math(&source);
                cell.push_str(math.as_deref().unwrap_or(source.trim()));
            }
            MdEvent::SoftBreak | MdEvent::HardBreak => cell.push(' '),
            _ => {}
        }
    }
    let mut table = String::new();
    for (i, row) in rows.iter().enumerate() {
        if i != 0 {
            table.push('\n');
        }
        for (j, (((cell, columns), width), alignment)) in
            row.iter().zip(&widths).zip(alignments).enumerate()
        {
            if j != 0 {
                table.push_str(" | ");
            }
            let pad = width - columns;
            if table.len() + cell.len() + pad > RENDER_LIMIT {
                return None;
            }
            let left = match alignment {
                Alignment::Right => pad,
                Alignment::Center => pad / 2,
                _ => 0,
            };
            table.push_str(&" ".repeat(left));
            table.push_str(cell);
            table.push_str(&" ".repeat(pad - left));
        }
    }
    Some(table)
}

#[cfg(test)]
pub(super) fn render_message(header: &str, body: &str) -> (String, Vec<MessageEntity>) {
    render_bounded(header, body).unwrap()
}
pub(super) fn render_bounded(header: &str, body: &str) -> Option<(String, Vec<MessageEntity>)> {
    let mut out = Markdown::default();
    out.styled(header, EntityKind::Bold);
    out.append("\n\n");
    let options = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_MATH;
    let mut events = Parser::new_ext(body, options).into_offset_iter();
    while let Some((event, source)) = events.next() {
        match event {
            MdEvent::Start(Tag::Table(alignments)) => {
                out.separate(2);
                let mut table = events
                    .by_ref()
                    .take_while(|(event, _)| !matches!(event, MdEvent::End(TagEnd::Table)));
                match monospace_table(&alignments, table.by_ref().map(|(event, _)| event)) {
                    Some(text) if out.text.len() + text.len() + 2 <= RENDER_LIMIT => {
                        out.styled(&text, EntityKind::Pre { language: None });
                    }
                    _ => {
                        // Drain any cells left after an early budget refusal.
                        table.for_each(drop);
                        out.write(body[source].trim_end());
                    }
                }
                out.separate(2);
            }
            MdEvent::Start(tag) => out.start(tag),
            MdEvent::End(tag) => out.end(tag),
            MdEvent::Text(text) | MdEvent::Html(text) | MdEvent::InlineHtml(text) => {
                out.write(&text)
            }
            MdEvent::Code(text) => out.styled(&text, EntityKind::Code),
            MdEvent::InlineMath(source) => match unicode_math(&source) {
                Some(math) => out.write(&math),
                None => out.styled(source.trim(), EntityKind::Code),
            },
            MdEvent::DisplayMath(source) => {
                out.separate(2);
                match unicode_math(&source) {
                    Some(math) => out.write(&math),
                    None => out.styled(
                        source.trim(),
                        EntityKind::Pre {
                            language: Some("latex".into()),
                        },
                    ),
                }
                out.separate(2);
            }
            MdEvent::SoftBreak | MdEvent::HardBreak => out.write("\n"),
            MdEvent::Rule => {
                out.separate(2);
                out.write("———");
                out.separate(2);
            }
            _ => {}
        }
        if out.text.len() > RENDER_LIMIT || out.entities.len() > 65_536 {
            return None;
        }
    }
    Some((out.text, exclusive_entities(out.entities)?))
}

#[cfg(test)]
#[path = "tests/formatting.rs"]
mod tests;
