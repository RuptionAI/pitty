//! Single-pass forgiving HTML tokenizer, landmark extractor, and entity decoder.
use super::*;
use std::collections::HashMap;

/// Readable text from HTML: (title, text). Scripts, styles, and other non-text
/// parts are dropped, as are navigation, footers, asides, and small forms. A
/// `<main>` or `<article>` with at least 400 characters of text replaces the
/// whole body. ARIA landmark roles count as the elements they stand for, since
/// many sites mark `<div>`s that way. The scan is one forgiving forward pass, so
/// malformed markup degrades the text instead of failing.
pub fn html_to_text(html: &str) -> (Option<String>, String) {
    let mut reader = Reader::default();
    for token in Tokens::new(html) {
        match token {
            Token::Text(text) => reader.text(text),
            Token::Raw(text) => reader.raw(text),
            Token::Start {
                name,
                attrs,
                self_closing,
            } => reader.start(name, landmark(attrs), self_closing),
            Token::End(name) => reader.end(&name),
        }
    }
    reader.finish()
}

/// The element an ARIA landmark role stands for, if any. Only the first role
/// token counts, as in ARIA.
pub(super) fn landmark(attrs: &str) -> Option<&'static str> {
    if !contains_ignore_case(attrs, "role") {
        return None;
    }
    let role = attribute(attrs, "role")?;
    match role
        .split_ascii_whitespace()
        .next()?
        .to_ascii_lowercase()
        .as_str()
    {
        "main" => Some("main"),
        "article" => Some("article"),
        "navigation" => Some("nav"),
        "contentinfo" => Some("footer"),
        "complementary" => Some("aside"),
        "search" => Some("search"),
        _ => None,
    }
}

/// Never page text: code, styling, metadata, media fallbacks, and form controls.
const HIDDEN: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "iframe", "head", "title", "textarea",
    "select", "canvas", "audio", "video", "object", "xmp", "noembed", "noframes",
];
/// Page furniture: cut from the text unless that would leave nothing to read.
const FURNITURE: &[&str] = &["nav", "footer", "aside", "form", "search"];
const VOID: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];
/// What `<head>` may hold; any other start tag ends an unclosed head, as in browsers.
const HEAD_CONTENT: &[&str] = &[
    "base", "basefont", "bgsound", "link", "meta", "title", "style", "script", "noscript",
    "template",
];
/// Start tags that end an open paragraph, as in browsers.
const CLOSES_P: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "li",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "table",
    "ul",
];

/// How many line breaks an element boundary is worth: 2 separates blocks with a
/// blank line, 1 starts a new line.
pub(super) fn break_weight(name: &str) -> u8 {
    match name {
        "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote" | "pre" | "table"
        | "figure" | "hr" | "section" | "article" | "header" | "main" | "dl" | "address"
        | "details" | "fieldset" | "hgroup" => 2,
        "div" | "li" | "tr" | "dt" | "dd" | "figcaption" | "caption" | "summary" | "legend"
        | "center" | "nav" | "footer" | "aside" | "form" | "body" | "ul" | "ol" | "menu"
        | "option" | "search" | "dialog" => 1,
        _ => 0,
    }
}

pub(super) struct Open {
    name: String,
    hidden: bool,
    pre: bool,
    list: bool,
    foreign: bool,
    /// A main or article: (is main, byte offset, characters, furniture characters).
    region: Option<(bool, usize, usize, usize)>,
    /// Furniture: (is a form, byte offset, characters).
    furniture: Option<(bool, usize, usize)>,
}

pub(super) struct Region {
    main: bool,
    start: usize,
    end: usize,
    chars: usize,
}

pub(super) struct Cut {
    form: bool,
    start: usize,
    end: usize,
    chars: usize,
}

/// Turns tokens into text in one pass. Furniture is written out but recorded as
/// cuts, and main/article elements as regions, so choosing what to keep at the
/// end needs no second scan.
#[derive(Default)]
pub(super) struct Reader {
    writer: Writer,
    stack: Vec<Open>,
    open: HashMap<String, usize>,
    hidden: usize,
    furniture: usize,
    pre: usize,
    lists: usize,
    foreign: usize,
    regions: Vec<Region>,
    cuts: Vec<Cut>,
    title: Option<String>,
    raw_owner: Option<String>,
}

impl Reader {
    fn is_open(&self, name: &str) -> bool {
        self.open.get(name).is_some_and(|count| *count > 0)
    }

    /// `landmark` is the element an ARIA role stands for; it decides only
    /// whether this element is a region or furniture.
    fn start(&mut self, name: String, landmark: Option<&str>, self_closing: bool) {
        while self.is_open("head") && !HEAD_CONTENT.contains(&name.as_str()) {
            self.close("head");
        }
        let raw = RAW_TEXT.contains(&name.as_str());
        self.raw_owner = (raw && !self_closing).then(|| name.clone());
        self.implied_end(&name);
        if self.hidden == 0 {
            self.boundary(&name, true);
        }
        let foreign = matches!(name.as_str(), "svg" | "math");
        // "/>" only closes elements in SVG and MathML, as in browsers, and raw-text
        // elements, so a stray `<script/>` cannot swallow the rest of the page.
        if VOID.contains(&name.as_str())
            || (self_closing && (foreign || raw || self.foreign > 0))
            || self.stack.len() >= MAX_DEPTH
        {
            return;
        }
        let visible = self.hidden == 0;
        let kind = landmark.unwrap_or(name.as_str());
        let region = (visible && matches!(kind, "main" | "article")).then(|| {
            (
                kind == "main",
                self.writer.out.len(),
                self.writer.chars,
                self.writer.furniture_chars,
            )
        });
        let furniture = (visible && FURNITURE.contains(&kind))
            .then(|| (kind == "form", self.writer.out.len(), self.writer.chars));
        let open = Open {
            hidden: HIDDEN.contains(&name.as_str()),
            pre: name == "pre",
            list: matches!(name.as_str(), "ul" | "ol" | "menu"),
            foreign,
            region,
            furniture,
            name,
        };
        self.hidden += usize::from(open.hidden);
        self.pre += usize::from(open.pre);
        self.lists += usize::from(open.list);
        self.foreign += usize::from(open.foreign);
        self.furniture += usize::from(open.furniture.is_some());
        self.writer.in_furniture = self.furniture > 0;
        *self.open.entry(open.name.clone()).or_default() += 1;
        self.stack.push(open);
    }

    fn end(&mut self, name: &str) {
        if name == "br" {
            // Browsers treat a stray </br> as <br>.
            if self.hidden == 0 {
                self.writer.line_break();
            }
            return;
        }
        let closed = self.close(name);
        if self.hidden == 0 && (closed || break_weight(name) > 0) {
            self.boundary(name, false);
        }
    }

    /// Pop through the nearest open `name`. Each element is pushed and popped
    /// once, and unknown end tags are rejected by the count, so this stays
    /// linear overall.
    fn close(&mut self, name: &str) -> bool {
        if !self.is_open(name) {
            return false;
        }
        while let Some(open) = self.stack.pop() {
            let found = open.name == name;
            self.release(open);
            if found {
                break;
            }
        }
        true
    }

    /// End tags HTML lets authors omit, checked only at the top of the stack.
    fn implied_end(&mut self, name: &str) {
        while let Some(top) = self.stack.last() {
            let closes = match top.name.as_str() {
                "p" => CLOSES_P.contains(&name),
                "li" => name == "li",
                "dt" | "dd" => matches!(name, "dt" | "dd"),
                "td" | "th" => matches!(name, "td" | "th" | "tr"),
                "tr" => name == "tr",
                "option" => matches!(name, "option" | "optgroup"),
                _ => false,
            };
            if !closes {
                break;
            }
            if let Some(open) = self.stack.pop() {
                self.release(open);
            }
        }
    }

    fn release(&mut self, open: Open) {
        if let Some(count) = self.open.get_mut(open.name.as_str()) {
            *count = count.saturating_sub(1);
        }
        self.hidden = self.hidden.saturating_sub(usize::from(open.hidden));
        self.pre = self.pre.saturating_sub(usize::from(open.pre));
        self.lists = self.lists.saturating_sub(usize::from(open.list));
        self.foreign = self.foreign.saturating_sub(usize::from(open.foreign));
        let end = self.writer.out.len();
        if let Some((form, start, chars)) = open.furniture {
            self.furniture = self.furniture.saturating_sub(1);
            self.writer.in_furniture = self.furniture > 0;
            self.cuts.push(Cut {
                form,
                start,
                end,
                chars: self.writer.chars.saturating_sub(chars),
            });
        }
        if let Some((main, start, chars, furniture)) = open.region {
            let written = self.writer.chars.saturating_sub(chars);
            let cut = self.writer.furniture_chars.saturating_sub(furniture);
            self.regions.push(Region {
                main,
                start,
                end,
                chars: written.saturating_sub(cut),
            });
        }
    }

    fn boundary(&mut self, name: &str, opening: bool) {
        match name {
            "br" => self.writer.line_break(),
            "td" | "th" => self.writer.space = true,
            "li" => {
                self.writer.block(1);
                self.writer.prefix = opening
                    .then(|| format!("{}- ", "  ".repeat(self.lists.saturating_sub(1).min(6))));
            }
            "ul" | "ol" | "menu" => self.writer.block(if self.lists > 0 { 1 } else { 2 }),
            _ => self.writer.block(break_weight(name)),
        }
    }

    fn text(&mut self, text: &str) {
        if self.hidden > 0 {
            return;
        }
        let text = decode_entities(text);
        if self.pre > 0 {
            self.writer.pre(&text);
        } else {
            self.writer.flow(&text);
        }
    }

    fn raw(&mut self, text: &str) {
        if self.title.is_none() && self.foreign == 0 && self.raw_owner.as_deref() == Some("title") {
            let title = one_line(&decode_entities(text));
            if !title.is_empty() {
                self.title = Some(title);
            }
        }
    }

    fn finish(mut self) -> (Option<String>, String) {
        while let Some(open) = self.stack.pop() {
            self.release(open);
        }
        let out = self.writer.out.as_str();
        let main = self
            .regions
            .iter()
            .filter(|region| region.main && region.chars >= MAIN_TEXT)
            .min_by_key(|region| region.start);
        let chosen = main.or_else(|| {
            self.regions
                .iter()
                .filter(|region| !region.main && region.chars >= MAIN_TEXT)
                .max_by_key(|region| region.chars)
        });
        let (start, end) = chosen.map_or((0, out.len()), |region| (region.start, region.end));
        let mut cuts: Vec<(usize, usize)> = self
            .cuts
            .iter()
            .filter(|cut| !cut.form || cut.chars < MAIN_TEXT)
            .map(|cut| (cut.start, cut.end))
            .collect();
        cuts.sort_unstable();
        let mut text = tidy(&without(out, start, end, &cuts));
        if text.is_empty() {
            // A page that is all navigation is better than an empty answer.
            text = tidy(&out[start..end]);
        }
        (self.title, text)
    }
}

/// `out[start..end]` without the sorted, possibly overlapping cut ranges.
pub(super) fn without(out: &str, start: usize, end: usize, cuts: &[(usize, usize)]) -> String {
    let mut text = String::with_capacity(end.saturating_sub(start));
    let mut cursor = start;
    for &(cut_start, cut_end) in cuts {
        let cut_start = cut_start.clamp(start, end);
        let cut_end = cut_end.clamp(start, end);
        if cut_start > cursor {
            text.push_str(&out[cursor..cut_start]);
        }
        cursor = cursor.max(cut_end);
    }
    if end > cursor {
        text.push_str(&out[cursor..end]);
    }
    text
}

/// Streams normalized text: whitespace runs collapse to one space, block
/// boundaries become at most two line breaks, and `pre` keeps its lines.
#[derive(Default)]
pub(super) struct Writer {
    out: String,
    chars: usize,
    /// Characters written inside furniture, which do not count toward a region.
    furniture_chars: usize,
    in_furniture: bool,
    space: bool,
    breaks: u8,
    prefix: Option<String>,
}

impl Writer {
    fn push(&mut self, c: char) {
        self.out.push(c);
        self.chars += 1;
        if self.in_furniture {
            self.furniture_chars += 1;
        }
    }

    /// Write the separators owed before the next visible character.
    fn flush(&mut self) {
        if self.out.is_empty() {
            self.breaks = 0;
        }
        if self.breaks > 0 {
            for _ in 0..self.breaks {
                self.push('\n');
            }
        } else if self.space && !self.out.is_empty() && !self.out.ends_with('\n') {
            self.push(' ');
        }
        self.breaks = 0;
        self.space = false;
        if let Some(prefix) = self.prefix.take() {
            for c in prefix.chars() {
                self.push(c);
            }
        }
    }

    fn flow(&mut self, text: &str) {
        for c in text.chars() {
            if c.is_whitespace() {
                self.space = true;
            } else if !invisible(c) {
                self.flush();
                self.push(c);
            }
        }
    }

    fn pre(&mut self, text: &str) {
        for c in text.chars() {
            match c {
                '\r' => {}
                '\n' | '\t' => {
                    self.flush();
                    self.push(c);
                }
                c if c.is_whitespace() => {
                    self.flush();
                    self.push(' ');
                }
                c if invisible(c) => {}
                c => {
                    self.flush();
                    self.push(c);
                }
            }
        }
    }

    fn block(&mut self, weight: u8) {
        self.breaks = self.breaks.max(weight);
    }

    fn line_break(&mut self) {
        self.breaks = (self.breaks + 1).min(2);
    }
}

/// Trailing spaces go, blank-line runs become one blank line, and the ends are
/// trimmed. Leading spaces stay for code indentation and nested lists.
pub(super) fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = false;
    for line in text.split('\n') {
        let line = line.trim_end();
        if line.is_empty() {
            blank = !out.is_empty();
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
            if blank {
                out.push('\n');
            }
        }
        blank = false;
        out.push_str(line);
    }
    out
}

/// One step of the HTML scan. Text is still entity-encoded.
pub(super) enum Token<'a> {
    Text(&'a str),
    Start {
        name: String,
        attrs: &'a str,
        self_closing: bool,
    },
    End(String),
    /// The contents of a raw-text element such as script, style, or title.
    Raw(&'a str),
}

/// Elements whose contents are not markup, so a "<" inside them is text.
const RAW_TEXT: &[&str] = &[
    "script", "style", "title", "textarea", "xmp", "iframe", "noembed", "noframes", "noscript",
];

/// A forgiving, forward-only HTML scanner. Every step consumes input and none
/// looks back, so the work is linear in the input even for malformed markup; an
/// unterminated tag or comment ends the document, as in browsers.
pub(super) struct Tokens<'a> {
    html: &'a str,
    pos: usize,
    raw: Option<String>,
}

impl<'a> Tokens<'a> {
    pub(super) fn new(html: &'a str) -> Self {
        Self {
            html,
            pos: 0,
            raw: None,
        }
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        let html = self.html;
        let bytes = html.as_bytes();
        if let Some(name) = self.raw.take() {
            let start = self.pos;
            self.pos = raw_end(html, start, &name);
            return Some(Token::Raw(&html[start..self.pos]));
        }
        loop {
            let start = self.pos;
            let rest = html.get(start..).filter(|rest| !rest.is_empty())?;
            if !rest.starts_with('<') {
                self.pos = start + rest.find('<').unwrap_or(rest.len());
                return Some(Token::Text(&html[start..self.pos]));
            }
            if let Some(body) = rest.strip_prefix("<!--") {
                // "<!-->" and "<!--->" are complete, empty comments.
                let length = if body.starts_with('>') {
                    1
                } else if body.starts_with("->") {
                    2
                } else {
                    body.find("-->").map_or(body.len(), |end| end + 3)
                };
                self.pos = start + 4 + length;
                continue;
            }
            if let Some(body) = rest.strip_prefix("<![CDATA[") {
                self.pos = start + 9 + body.find("]]>").map_or(body.len(), |end| end + 3);
                continue;
            }
            match bytes.get(start + 1) {
                Some(b'!' | b'?') => {
                    self.pos = past(html, start + 2, '>');
                }
                Some(b'/') => {
                    if !bytes.get(start + 2).is_some_and(u8::is_ascii_alphabetic) {
                        self.pos = past(html, start + 2, '>');
                        continue;
                    }
                    let end = name_end(bytes, start + 2);
                    let Some(close) = html[end..].find('>') else {
                        self.pos = bytes.len();
                        return None;
                    };
                    self.pos = end + close + 1;
                    return Some(Token::End(html[start + 2..end].to_ascii_lowercase()));
                }
                Some(c) if c.is_ascii_alphabetic() => {
                    let end = name_end(bytes, start + 1);
                    let Some(close) = tag_close(bytes, end) else {
                        self.pos = bytes.len();
                        return None;
                    };
                    let name = html[start + 1..end].to_ascii_lowercase();
                    let attrs = &html[end..close];
                    let self_closing = attrs.ends_with('/');
                    self.pos = close + 1;
                    if !self_closing && RAW_TEXT.contains(&name.as_str()) {
                        self.raw = Some(name.clone());
                    }
                    return Some(Token::Start {
                        name,
                        attrs,
                        self_closing,
                    });
                }
                _ => {
                    self.pos = start + 1;
                    return Some(Token::Text(&html[start..start + 1]));
                }
            }
        }
    }
}

/// The position just past the next `target` at or after `from`, or the end.
pub(super) fn past(html: &str, from: usize, target: char) -> usize {
    html.get(from..)
        .and_then(|rest| rest.find(target))
        .map_or(html.len(), |at| from + at + target.len_utf8())
}

pub(super) fn name_end(bytes: &[u8], from: usize) -> usize {
    let mut at = from;
    while bytes
        .get(at)
        .is_some_and(|c| !c.is_ascii_whitespace() && !matches!(c, b'/' | b'>'))
    {
        at += 1;
    }
    at
}

/// The ">" that ends a start tag, skipping quoted attribute values.
pub(super) fn tag_close(bytes: &[u8], from: usize) -> Option<usize> {
    let mut at = from;
    while at < bytes.len() {
        match bytes[at] {
            b'>' => return Some(at),
            b'=' => {
                at += 1;
                while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
                    at += 1;
                }
                if let Some(&quote @ (b'"' | b'\'')) = bytes.get(at) {
                    at += 1;
                    while bytes.get(at).is_some_and(|c| *c != quote) {
                        at += 1;
                    }
                    at += 1;
                }
            }
            _ => at += 1,
        }
    }
    None
}

/// Where a raw-text element ends: its end tag, or the end of input.
pub(super) fn raw_end(html: &str, from: usize, name: &str) -> usize {
    let bytes = html.as_bytes();
    let mut at = from;
    while let Some(found) = html.get(at..).and_then(|rest| rest.find("</")) {
        let tag = at + found;
        let after = tag + 2 + name.len();
        if bytes
            .get(tag + 2..after)
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name.as_bytes()))
            && bytes
                .get(after)
                .is_none_or(|c| c.is_ascii_whitespace() || matches!(c, b'/' | b'>'))
        {
            return tag;
        }
        at = tag + 2;
    }
    html.len()
}

/// The entity-decoded value of the first attribute named `wanted`.
pub(super) fn attribute(attrs: &str, wanted: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at].is_ascii_whitespace() || bytes[at] == b'/' {
            at += 1;
            continue;
        }
        let start = at;
        while bytes
            .get(at)
            .is_some_and(|c| !c.is_ascii_whitespace() && !matches!(c, b'=' | b'/' | b'>'))
        {
            at += 1;
        }
        if at == start {
            at += 1;
            continue;
        }
        let name = &attrs[start..at];
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        let mut value = "";
        if bytes.get(at) == Some(&b'=') {
            at += 1;
            while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
                at += 1;
            }
            if let Some(&quote @ (b'"' | b'\'')) = bytes.get(at) {
                let begin = at + 1;
                let end = attrs
                    .get(begin..)
                    .and_then(|rest| rest.find(char::from(quote)))
                    .map_or(attrs.len(), |found| begin + found);
                value = attrs.get(begin..end).unwrap_or_default();
                at = end + 1;
            } else {
                let begin = at;
                while bytes
                    .get(at)
                    .is_some_and(|c| !c.is_ascii_whitespace() && *c != b'>')
                {
                    at += 1;
                }
                value = &attrs[begin..at];
            }
        }
        if name.eq_ignore_ascii_case(wanted) {
            return Some(decode_entities(value));
        }
    }
    None
}

/// Inline markup providers put in titles and snippets. Only known HTML names
/// are stripped, so text such as `Vec<T>` survives.
const MARKUP: &[&str] = &[
    "a",
    "abbr",
    "b",
    "bdi",
    "bdo",
    "big",
    "blockquote",
    "br",
    "cite",
    "code",
    "del",
    "dfn",
    "div",
    "em",
    "font",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "mark",
    "ol",
    "p",
    "pre",
    "q",
    "s",
    "samp",
    "small",
    "span",
    "strike",
    "strong",
    "sub",
    "sup",
    "table",
    "tbody",
    "td",
    "th",
    "thead",
    "time",
    "tr",
    "tt",
    "u",
    "ul",
    "var",
    "wbr",
];

pub(super) fn strip_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        if let Some(comment) = tail.strip_prefix("<!--") {
            rest = comment.find("-->").map_or("", |end| &comment[end + 3..]);
            continue;
        }
        let Some((name, after)) = markup_name(tail) else {
            out.push('<');
            rest = &tail[1..];
            continue;
        };
        match tail[after..].find('>') {
            Some(close) => {
                if matches!(
                    name.as_str(),
                    "br" | "p" | "div" | "li" | "tr" | "td" | "th" | "hr"
                ) {
                    out.push(' ');
                }
                rest = &tail[after + close + 1..];
            }
            None => {
                // Nothing later can close a tag either, so the rest is text.
                out.push_str(tail);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// A known tag name after "<" or "</", and the offset where it ends.
pub(super) fn markup_name(tail: &str) -> Option<(String, usize)> {
    let bytes = tail.as_bytes();
    let start = if bytes.get(1) == Some(&b'/') { 2 } else { 1 };
    let length = bytes
        .get(start..)?
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric())
        .count();
    let name = tail[start..start + length].to_ascii_lowercase();
    let after = start + length;
    let ends = bytes
        .get(after)
        .is_none_or(|c| c.is_ascii_whitespace() || matches!(c, b'>' | b'/'));
    (length > 0 && ends && MARKUP.contains(&name.as_str())).then_some((name, after))
}

/// A search title or snippet as one display line: tags stripped, entities
/// decoded, invisible characters removed, whitespace collapsed, and capped.
pub(super) fn clean_inline(raw: &str, max_chars: usize) -> String {
    cap(
        one_line(&decode_entities(&strip_tags(head(raw, FIELD_BYTES)))),
        max_chars,
    )
}

/// Invisible and control characters removed, whitespace collapsed to spaces.
pub(super) fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
        } else if !invisible(c) {
            if space {
                out.push(' ');
                space = false;
            }
            out.push(c);
        }
    }
    out
}

/// At most `max_chars` characters, ending in "…" when shortened.
pub(super) fn cap(text: String, max_chars: usize) -> String {
    if text.char_indices().nth(max_chars).is_none() {
        return text;
    }
    let end = text
        .char_indices()
        .nth(max_chars.saturating_sub(1))
        .map_or(text.len(), |(at, _)| at);
    format!("{}…", text[..end].trim_end())
}

/// The longest prefix of at most `max_bytes` that ends on a character boundary.
pub(super) fn head(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Characters that would reach the model or terminal without being seen:
/// controls, bidirectional overrides and isolates, and zero-width marks.
pub(super) fn invisible(c: char) -> bool {
    let zero_width = matches!(c, '\u{ad}' | '\u{200b}' | '\u{2060}' | '\u{feff}');
    let bidi = matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    c.is_control() || zero_width || bidi
}

pub(super) fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let hex = |at: usize| bytes.get(at).and_then(|c| char::from(*c).to_digit(16));
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%'
            && let (Some(high), Some(low)) = (hex(at + 1), hex(at + 2))
        {
            out.push(((high << 4) | low) as u8);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub(super) fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        match entity(rest) {
            Some((c, used)) => {
                out.push(c);
                rest = &rest[used..];
            }
            None => out.push('&'),
        }
    }
    out.push_str(rest);
    out
}

/// One character reference after "&": numeric with or without ";", or named
/// with ";". A few common names also decode without ";" unless "=" follows,
/// as browsers do, which keeps query strings like `&copy=2` intact.
pub(super) fn entity(text: &str) -> Option<(char, usize)> {
    let bytes = text.as_bytes();
    if bytes.first() == Some(&b'#') {
        let hex = matches!(bytes.get(1), Some(b'x' | b'X'));
        let (radix, start) = if hex { (16, 2) } else { (10, 1) };
        let mut value: u32 = 0;
        let mut end = start;
        while let Some(digit) = bytes.get(end).and_then(|c| char::from(*c).to_digit(radix)) {
            value = value.saturating_mul(radix).saturating_add(digit);
            end += 1;
        }
        if end == start {
            return None;
        }
        if bytes.get(end) == Some(&b';') {
            end += 1;
        }
        return Some((numeric(value), end));
    }
    let length = bytes
        .iter()
        .take(32)
        .take_while(|c| c.is_ascii_alphanumeric())
        .count();
    let name = &text[..length];
    if bytes.get(length) == Some(&b';') {
        return named(name).map(|c| (c, length + 1));
    }
    let legacy = matches!(name, "amp" | "lt" | "gt" | "quot" | "nbsp" | "copy" | "reg");
    if legacy && bytes.get(length) != Some(&b'=') {
        named(name).map(|c| (c, length))
    } else {
        None
    }
}

pub(super) fn numeric(value: u32) -> char {
    match value {
        0 => '\u{fffd}',
        // HTML reads these C1 control codes as their Windows-1252 characters.
        0x80..=0x9f => windows_1252(value),
        _ => char::from_u32(value).unwrap_or('\u{fffd}'),
    }
}

pub(super) fn windows_1252(value: u32) -> char {
    match value {
        0x80 => '€',
        0x82 => '‚',
        0x83 => 'ƒ',
        0x84 => '„',
        0x85 => '…',
        0x86 => '†',
        0x87 => '‡',
        0x88 => 'ˆ',
        0x89 => '‰',
        0x8a => 'Š',
        0x8b => '‹',
        0x8c => 'Œ',
        0x8e => 'Ž',
        0x91 => '‘',
        0x92 => '’',
        0x93 => '“',
        0x94 => '”',
        0x95 => '•',
        0x96 => '–',
        0x97 => '—',
        0x98 => '˜',
        0x99 => '™',
        0x9a => 'š',
        0x9b => '›',
        0x9c => 'œ',
        0x9e => 'ž',
        0x9f => 'Ÿ',
        _ => '\u{fffd}',
    }
}

/// HTML 4's Latin-1 entities name U+00A0 through U+00FF in order.
const LATIN1: [&str; 96] = [
    "nbsp", "iexcl", "cent", "pound", "curren", "yen", "brvbar", "sect", "uml", "copy", "ordf",
    "laquo", "not", "shy", "reg", "macr", "deg", "plusmn", "sup2", "sup3", "acute", "micro",
    "para", "middot", "cedil", "sup1", "ordm", "raquo", "frac14", "frac12", "frac34", "iquest",
    "Agrave", "Aacute", "Acirc", "Atilde", "Auml", "Aring", "AElig", "Ccedil", "Egrave", "Eacute",
    "Ecirc", "Euml", "Igrave", "Iacute", "Icirc", "Iuml", "ETH", "Ntilde", "Ograve", "Oacute",
    "Ocirc", "Otilde", "Ouml", "times", "Oslash", "Ugrave", "Uacute", "Ucirc", "Uuml", "Yacute",
    "THORN", "szlig", "agrave", "aacute", "acirc", "atilde", "auml", "aring", "aelig", "ccedil",
    "egrave", "eacute", "ecirc", "euml", "igrave", "iacute", "icirc", "iuml", "eth", "ntilde",
    "ograve", "oacute", "ocirc", "otilde", "ouml", "divide", "oslash", "ugrave", "uacute", "ucirc",
    "uuml", "yacute", "thorn", "yuml",
];
/// Lowercase Greek letters from U+03B1; capitalized names start at U+0391.
const GREEK: [&str; 25] = [
    "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "kappa",
    "lambda", "mu", "nu", "xi", "omicron", "pi", "rho", "sigmaf", "sigma", "tau", "upsilon", "phi",
    "chi", "psi", "omega",
];

/// HTML 4's named character references, plus `&apos;`. HTML5's longer list is
/// mostly math symbols that real pages write as characters instead.
pub(super) fn named(name: &str) -> Option<char> {
    if let Some(index) = LATIN1.iter().position(|entry| *entry == name) {
        return char::from_u32(0xa0 + index as u32);
    }
    if let Some(index) = GREEK.iter().position(|entry| *entry == name) {
        return char::from_u32(0x3b1 + index as u32);
    }
    if name.starts_with(|c: char| c.is_ascii_uppercase()) {
        let lower = name.to_ascii_lowercase();
        if lower[1..] == name[1..]
            && lower != "sigmaf"
            && let Some(index) = GREEK.iter().position(|entry| *entry == lower)
        {
            return char::from_u32(0x391 + index as u32);
        }
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "ensp" => '\u{2002}',
        "emsp" => '\u{2003}',
        "thinsp" => '\u{2009}',
        "zwnj" => '\u{200c}',
        "zwj" => '\u{200d}',
        "lrm" => '\u{200e}',
        "rlm" => '\u{200f}',
        "ndash" => '–',
        "mdash" => '—',
        "lsquo" => '‘',
        "rsquo" => '’',
        "sbquo" => '‚',
        "ldquo" => '“',
        "rdquo" => '”',
        "bdquo" => '„',
        "dagger" => '†',
        "Dagger" => '‡',
        "bull" => '•',
        "hellip" => '…',
        "permil" => '‰',
        "prime" => '′',
        "Prime" => '″',
        "lsaquo" => '‹',
        "rsaquo" => '›',
        "oline" => '‾',
        "frasl" => '⁄',
        "euro" => '€',
        "trade" => '™',
        "larr" => '←',
        "uarr" => '↑',
        "rarr" => '→',
        "darr" => '↓',
        "harr" => '↔',
        "lArr" => '⇐',
        "rArr" => '⇒',
        "hArr" => '⇔',
        "minus" => '−',
        "lowast" => '∗',
        "radic" => '√',
        "infin" => '∞',
        "ne" => '≠',
        "le" => '≤',
        "ge" => '≥',
        "asymp" => '≈',
        "equiv" => '≡',
        "sum" => '∑',
        "prod" => '∏',
        "part" => '∂',
        "nabla" => '∇',
        "isin" => '∈',
        "notin" => '∉',
        "forall" => '∀',
        "exist" => '∃',
        "empty" => '∅',
        "and" => '∧',
        "or" => '∨',
        "cap" => '∩',
        "cup" => '∪',
        "int" => '∫',
        "there4" => '∴',
        "sim" => '∼',
        "prop" => '∝',
        "ang" => '∠',
        "sdot" => '⋅',
        "sub" => '⊂',
        "sup" => '⊃',
        "sube" => '⊆',
        "supe" => '⊇',
        "lceil" => '⌈',
        "rceil" => '⌉',
        "lfloor" => '⌊',
        "rfloor" => '⌋',
        "lang" => '⟨',
        "rang" => '⟩',
        "loz" => '◊',
        "spades" => '♠',
        "clubs" => '♣',
        "hearts" => '♥',
        "diams" => '♦',
        "OElig" => 'Œ',
        "oelig" => 'œ',
        "Scaron" => 'Š',
        "scaron" => 'š',
        "Yuml" => 'Ÿ',
        "fnof" => 'ƒ',
        "circ" => 'ˆ',
        "tilde" => '˜',
        _ => return None,
    })
}
