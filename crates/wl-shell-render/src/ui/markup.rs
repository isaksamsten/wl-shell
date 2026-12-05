//! The small, literal-by-default markup language of desktop notifications.

use std::ops::Range;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// A one-based index into `Markup::links`.
    pub link: usize,
}

pub(super) struct Markup {
    pub text: String,
    pub spans: Vec<(Range<usize>, Style)>,
    pub links: Vec<String>,
}

impl Markup {
    fn push(&mut self, text: &str, style: Style) {
        if text.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(text);
        let end = self.text.len();
        if let Some((span, old)) = self.spans.last_mut()
            && *old == style
        {
            span.end = end;
        } else {
            self.spans.push((start..end, style));
        }
    }
}

fn entity(s: &str) -> Option<(char, usize)> {
    let tail = s.get(1..)?;
    let end = tail.bytes().take(12).position(|b| b == b';')?;
    let name = &tail[..end];
    let c = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => {
            let n = name.strip_prefix('#')?;
            let n = match n.strip_prefix('x') {
                Some(n) => u32::from_str_radix(n, 16).ok()?,
                None => n.parse().ok()?,
            };
            char::from_u32(n).filter(|c| !c.is_control())?
        }
    };
    Some((c, name.len() + 2))
}

fn unescape(mut s: &str) -> String {
    let mut out = String::new();
    while let Some(c) = s.chars().next() {
        if c == '&'
            && let Some((c, n)) = entity(s)
        {
            out.push(c);
            s = &s[n..];
        } else {
            out.push(c);
            s = &s[c.len_utf8()..];
        }
    }
    out
}

/// The end of a tag, ignoring `>` inside a quoted attribute.
fn tag_end(s: &str) -> Option<usize> {
    let mut quote = None;
    for (i, c) in s.char_indices().skip(1) {
        match (quote, c) {
            (None, '>') => return Some(i),
            (_, '<') => return None,
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if q == c => quote = None,
            _ => {}
        }
    }
    None
}

fn attr(mut s: &str, name: &str) -> Option<String> {
    while !s.trim_start().is_empty() {
        s = s.trim_start();
        let (key, rest) = s.split_once('=')?;
        let rest = rest.trim_start();
        let q = rest.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
        let (value, rest) = rest[1..].split_once(q)?;
        if key.trim_end() == name {
            return Some(unescape(value));
        }
        s = rest;
    }
    None
}

pub(super) fn parse(mut s: &str) -> Markup {
    let mut out = Markup {
        text: String::new(),
        spans: Vec::new(),
        links: Vec::new(),
    };
    let mut style = Style::default();
    let mut stack = Vec::new();
    while !s.is_empty() {
        let tag_end = s.starts_with('<').then(|| tag_end(s)).flatten();
        if let Some(end) = tag_end {
            let tag = s[1..end].trim_end();
            let name = tag.split_ascii_whitespace().next().unwrap_or("");
            if let Some(close) = name.strip_prefix('/')
                && tag == name
                && stack.last().is_some_and(|(tag, _)| *tag == close)
            {
                style = stack.pop().unwrap().1;
            } else {
                let mut next = style;
                match name {
                    "b" if tag == name => next.bold = true,
                    "i" if tag == name => next.italic = true,
                    "u" if tag == name => next.underline = true,
                    "a" if let Some(url) = attr(&tag[1..], "href") => {
                        out.links.push(url);
                        next.link = out.links.len();
                        next.underline = true;
                    }
                    "img" | "img/" => out.push(&attr(&tag[3..], "alt").unwrap_or_default(), style),
                    _ => out.push(&s[..=end], style),
                }
                if matches!(name, "b" | "i" | "u" | "a")
                    && (next != style || (name != "a" && tag == name))
                {
                    stack.push((name, style));
                    style = next;
                }
            }
            s = &s[end + 1..];
        } else if s.starts_with('&')
            && let Some((c, n)) = entity(s)
        {
            out.push(c.encode_utf8(&mut [0; 4]), style);
            s = &s[n..];
        } else {
            let first = s.chars().next().unwrap().len_utf8();
            let end = s[first..].find(['&', '<']).map_or(s.len(), |i| first + i);
            out.push(&s[..end], style);
            s = &s[end..];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_markup_is_literal_except_for_the_allowlist() {
        let m = parse(
            "<b>B<i>I</i></b> <u>U</u> <a href='https://e.test/?a=1&amp;b=2'>é</a> <img src='nope' alt='A &lt; B'/> <script>hi</script> &lt;b&gt;",
        );
        assert_eq!(m.text, "BI U é A < B <script>hi</script> <b>");
        assert_eq!(m.links, ["https://e.test/?a=1&b=2"]);
        let styles: Vec<_> = m
            .spans
            .iter()
            .map(|(r, s)| (&m.text[r.clone()], *s))
            .collect();
        assert!(styles[0].1.bold && styles[1].1.bold && styles[1].1.italic);
        assert!(styles.iter().any(|(t, s)| *t == "U" && s.underline));
        assert!(styles.iter().any(|(t, s)| *t == "é" && s.link == 1));
    }
}
