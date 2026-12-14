//! Inline-markup handling for HTML segments.
//!
//! A segment such as `Read <a href="/x">the <b>full</b> story</a>.` is parsed into
//! plain text (`Read the full story.`) plus a tree of inline elements, each covering
//! a byte range of that text. After translation, every target token inherits the
//! element path of the source token it is most aligned to (the model's soft
//! alignment, as Bergamot/Firefox do), and the output is re-rendered by opening and
//! closing the *original* tags (copied verbatim from the input) around runs of
//! tokens. Tags are never synthesised: only tags that were in the input come out.

/// Elements that never have content.
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source",
    "track", "wbr",
];

#[derive(Debug, Clone)]
pub struct Elem {
    /// The opening tag exactly as it appeared (`<a href="/x">`), or for a void /
    /// textless element the whole raw element (`<img src=…>`, `<span></span>`).
    pub open: String,
    /// `</name>`, empty for void/literal elements.
    pub close: String,
    pub parent: Option<usize>,
    /// Byte range in `Markup::text` (start == end for void/literal elements).
    pub start: usize,
    pub end: usize,
    /// Void or textless: emitted literally at its position.
    pub literal: bool,
    /// Swallowed by a textless ancestor (already part of that ancestor's raw text).
    pub absorbed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Markup {
    /// Entity-decoded text with all tags removed.
    pub text: String,
    pub elems: Vec<Elem>,
    /// For every byte of `text`: deepest covering (non-literal) element + 1, 0 = none.
    ctx: Vec<u32>,
}

/// A rendering unit produced by translation.
#[derive(Debug, Clone)]
pub enum Piece {
    /// Translated text (unescaped) inside the given element path (outermost first).
    Text(String, Vec<usize>),
    /// Untranslated separator text (whitespace). With a path, elements not on that
    /// path are closed first (no new ones are opened for whitespace); without, it is
    /// emitted inside whatever is open.
    Raw(String, Option<Vec<usize>>),
    /// A literal element (img, br, empty span …), emitted verbatim.
    Literal(usize),
}

impl Markup {
    pub fn has_elements(&self) -> bool {
        !self.elems.is_empty()
    }

    /// Element path (outermost → innermost) covering text byte `pos`.
    pub fn path_at(&self, pos: usize) -> Vec<usize> {
        match self.ctx.get(pos).copied().unwrap_or(0) {
            0 => Vec::new(),
            e => self.path_of(e as usize - 1),
        }
    }

    /// Path from the root to (and including) element `e`.
    pub fn path_of(&self, e: usize) -> Vec<usize> {
        let mut p = vec![e];
        let mut cur = self.elems[e].parent;
        while let Some(c) = cur {
            p.push(c);
            cur = self.elems[c].parent;
        }
        p.reverse();
        p
    }

    /// Path of the first non-whitespace char in `text[a..b]` (or of `a`).
    pub fn path_in(&self, a: usize, b: usize) -> Vec<usize> {
        let b = ceil_boundary(&self.text, b);
        let a = floor_boundary(&self.text, a.min(b));
        let pos = self.text[a..b]
            .char_indices()
            .find(|(_, c)| !c.is_whitespace())
            .map(|(i, _)| a + i)
            .unwrap_or(a);
        self.path_at(pos)
    }

    /// True when every non-whitespace char of `text[a..b]` has the same path and no
    /// literal element sits strictly inside the range — such a sentence can be
    /// translated as plain text and wrapped as a whole.
    pub fn uniform(&self, a: usize, b: usize) -> bool {
        let mut first: Option<u32> = None;
        for (i, c) in self.text[a..b].char_indices() {
            if c.is_whitespace() {
                continue;
            }
            let v = self.ctx[a + i];
            match first {
                None => first = Some(v),
                Some(f) if f != v => return false,
                _ => {}
            }
        }
        !self.literals().any(|(_, p)| p > a && p < b)
    }

    /// Literal (void / textless) elements in document order with their text position.
    pub fn literals(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.elems
            .iter()
            .enumerate()
            .filter(|(_, e)| e.literal && !e.absorbed)
            .map(|(i, e)| (i, e.start))
    }

    /// Parse an HTML fragment. Never fails: malformed markup degrades to text.
    pub fn parse(html: &str) -> Markup {
        let mut m = Markup::default();
        let mut stack: Vec<(usize, String)> = Vec::new(); // (elem index, tag name)
        // Raw byte offset in `html` where each element's opening tag began.
        let mut raw_start: Vec<usize> = Vec::new();
        let b = html.as_bytes();
        let mut i = 0;
        let mut text_from = 0;

        while i < b.len() {
            if b[i] != b'<' {
                i += 1;
                continue;
            }
            // Comment.
            if html[i..].starts_with("<!--") {
                decode_into(&html[text_from..i], &mut m.text);
                let end = html[i + 4..].find("-->").map(|e| i + 4 + e + 3).unwrap_or(b.len());
                i = end;
                text_from = i;
                continue;
            }
            let closing = b.get(i + 1) == Some(&b'/');
            let name_at = if closing { i + 2 } else { i + 1 };
            if !b.get(name_at).is_some_and(|c| c.is_ascii_alphabetic()) {
                i += 1; // a literal '<'
                continue;
            }
            let Some(tag_end) = find_tag_end(b, name_at) else {
                i += 1;
                continue;
            };
            decode_into(&html[text_from..i], &mut m.text);
            let name_end = html[name_at..tag_end]
                .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
                .map(|e| name_at + e)
                .unwrap_or(tag_end);
            let name = html[name_at..name_end].to_ascii_lowercase();
            let pos = m.text.len();

            if closing {
                if let Some(depth) = stack.iter().rposition(|(_, n)| *n == name) {
                    while stack.len() > depth {
                        let (e, _) = stack.pop().unwrap();
                        m.elems[e].end = pos;
                        if m.elems[e].start == pos {
                            // Textless element: keep it whole, verbatim.
                            m.elems[e].literal = true;
                            m.elems[e].open = html[raw_start[e]..tag_end + 1].to_string();
                            m.elems[e].close.clear();
                        }
                    }
                }
                // A stray close tag is dropped.
            } else {
                let self_closing = tag_end > 0 && b[tag_end - 1] == b'/';
                let void = self_closing || VOID.contains(&name.as_str());
                let parent = stack.last().map(|(e, _)| *e);
                let idx = m.elems.len();
                m.elems.push(Elem {
                    open: html[i..tag_end + 1].to_string(),
                    close: if void { String::new() } else { format!("</{name}>") },
                    parent,
                    start: pos,
                    end: pos,
                    literal: void,
                    absorbed: false,
                });
                raw_start.push(i);
                if !void {
                    stack.push((idx, name));
                }
            }
            i = tag_end + 1;
            text_from = i;
        }
        decode_into(&html[text_from..], &mut m.text);
        let len = m.text.len();
        while let Some((e, _)) = stack.pop() {
            m.elems[e].end = len;
            if m.elems[e].start == len {
                m.elems[e].literal = true;
                m.elems[e].open = html[raw_start[e]..].to_string();
                m.elems[e].close.clear();
            }
        }
        // Descendants of a textless element are already inside its raw text.
        for e in 0..m.elems.len() {
            let mut cur = m.elems[e].parent;
            while let Some(c) = cur {
                if m.elems[c].literal {
                    m.elems[e].absorbed = true;
                    break;
                }
                cur = m.elems[c].parent;
            }
        }
        // Per-byte deepest element. Elements are in document order, so a later
        // (deeper or following) element overwrites its ancestors' marks.
        m.ctx = vec![0; len];
        for (e, el) in m.elems.iter().enumerate() {
            if el.literal || el.absorbed {
                continue;
            }
            for v in &mut m.ctx[el.start..el.end] {
                *v = e as u32 + 1;
            }
        }
        m
    }

    /// Render pieces back to HTML, re-opening the original tags around runs.
    pub fn render(&self, pieces: &[Piece]) -> String {
        let mut out = String::new();
        let mut stack: Vec<usize> = Vec::new();
        for p in pieces {
            match p {
                Piece::Raw(s, path) => {
                    if let Some(path) = path {
                        let common = stack.iter().zip(path).take_while(|(a, b)| a == b).count();
                        while stack.len() > common {
                            let e = stack.pop().unwrap();
                            out.push_str(&self.elems[e].close);
                        }
                    }
                    escape_into(s, &mut out)
                }
                Piece::Literal(e) => out.push_str(&self.elems[*e].open),
                Piece::Text(s, path) => {
                    let common = stack.iter().zip(path).take_while(|(a, b)| a == b).count();
                    while stack.len() > common {
                        let e = stack.pop().unwrap();
                        out.push_str(&self.elems[e].close);
                    }
                    if path.len() > common {
                        // Keep a word's leading space outside the tag being opened.
                        let rest = s.trim_start();
                        escape_into(&s[..s.len() - rest.len()], &mut out);
                        for &e in &path[common..] {
                            out.push_str(&self.elems[e].open);
                            stack.push(e);
                        }
                        escape_into(rest, &mut out);
                    } else {
                        escape_into(s, &mut out);
                    }
                }
            }
        }
        while let Some(e) = stack.pop() {
            out.push_str(&self.elems[e].close);
        }
        out
    }
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Decode SentencePiece byte-fallback pieces (`<0xC2><0xB0>` → `°`) that the
/// detokenizer leaves in its output for characters outside the vocabulary.
pub fn fix_byte_fallback(s: &str) -> String {
    if !s.contains("<0x") {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut bytes: Vec<u8> = Vec::new();
    let mut rest = s;
    loop {
        let parsed = rest.strip_prefix("<0x").and_then(|r| {
            let hex = r.get(..2)?;
            let v = u8::from_str_radix(hex, 16).ok()?;
            r[2..].strip_prefix('>').map(|tail| (v, tail))
        });
        match parsed {
            Some((v, tail)) => {
                bytes.push(v);
                rest = tail;
            }
            None => {
                if !bytes.is_empty() {
                    out.push_str(&String::from_utf8_lossy(&bytes));
                    bytes.clear();
                }
                let Some(c) = rest.chars().next() else { break };
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    out
}

/// Index of the `>` ending a tag that starts before `from`, honouring quotes.
fn find_tag_end(b: &[u8], from: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (k, &c) in b.iter().enumerate().skip(from) {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => quote = Some(c),
            None if c == b'>' => return Some(k),
            None if c == b'<' => return None, // not a tag after all
            None => {}
        }
    }
    None
}

/// Decode HTML character references into `out`.
pub fn decode_into(s: &str, out: &mut String) {
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let semi = rest.bytes().take(12).position(|c| c == b';');
        let decoded = semi.and_then(|semi| {
            let ent = &rest[1..semi];
            let ch = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
                }
                _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
                _ => None,
            };
            ch.map(|c| (c, semi + 1))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
}

#[cfg(test)]
fn decode(s: &str) -> String {
    let mut o = String::new();
    decode_into(s, &mut o);
    o
}

/// Escape text for HTML element content.
pub fn escape_into(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            c => out.push(c),
        }
    }
}

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    escape_into(s, &mut o);
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_inline_markup() {
        let m = Markup::parse(r#"Read <a href="/x?a=1&amp;b=2">the <b>full</b> story</a> &amp; more."#);
        assert_eq!(m.text, "Read the full story & more.");
        assert_eq!(m.elems.len(), 2);
        assert_eq!(&m.text[m.elems[0].start..m.elems[0].end], "the full story");
        assert_eq!(&m.text[m.elems[1].start..m.elems[1].end], "full");
        assert_eq!(m.path_at(m.text.find("full").unwrap()), vec![0, 1]);
        assert!(!m.uniform(0, m.text.len()));
    }

    #[test]
    fn literals_and_quotes() {
        let m = Markup::parse(r#"a<img alt="x > y" src=q>b<span></span>c<br/>"#);
        assert_eq!(m.text, "abc");
        let lits: Vec<_> = m.literals().collect();
        assert_eq!(lits.len(), 3);
        assert_eq!(m.elems[0].open, r#"<img alt="x > y" src=q>"#);
        assert_eq!(m.elems[1].open, "<span></span>");
    }

    #[test]
    fn render_roundtrip_shape() {
        let m = Markup::parse("Hello <b>big</b> world");
        let pieces = vec![
            Piece::Text("Hallo".into(), vec![]),
            Piece::Text(" große".into(), vec![0]),
            Piece::Text(" Welt".into(), vec![]),
        ];
        assert_eq!(m.render(&pieces), "Hallo <b>große</b> Welt");
    }

    #[test]
    fn byte_fallback_decodes() {
        assert_eq!(fix_byte_fallback("46<0xC2><0xB0> 37<0xE2><0x80><0xB2> N"), "46° 37′ N");
        assert_eq!(fix_byte_fallback("a <0xZZ> b"), "a <0xZZ> b");
        assert_eq!(decode("Stra&szlig;e &amp; Gro\u{df}"), "Stra&szlig;e & Gro\u{df}");
    }

    #[test]
    fn literal_lt_and_bad_entities_survive() {
        let m = Markup::parse("a < b &unknown; c");
        assert_eq!(m.text, "a < b &unknown; c");
        assert_eq!(escape(&m.text), "a &lt; b &amp;unknown; c");
    }
}
