//! File completion in Markdown source. Byte ranges are in the editor's
//! text (not the note's frontmatter).

use std::ops::Range;
use std::path::Path;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use wl_shell_render::files::{file_uri, is_preview_image};

use crate::{bar, files};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    ImageLabel,
    ImageDestination,
    FileDestination,
}

impl Kind {
    fn image(self) -> bool {
        self != Self::FileDestination
    }

    pub fn keeps_query(self, query: &str) -> bool {
        !query.contains(['\n', '\r', if self == Self::ImageLabel { ']' } else { ')' }])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trigger {
    pub kind: Kind,
    /// The start of `![` or `[` before the label; used for placement too.
    pub start: usize,
    pub label: Range<usize>,
    pub query: Range<usize>,
}

/// The unfinished link or image to the left of the caret, if any.
/// Only the current source line is a query. A stack pairs brackets so
/// nested brackets and escaped brackets in a typed label stay intact.
pub fn trigger(text: &str, caret: usize) -> Option<Trigger> {
    let before = text.get(..caret)?;
    let line = before.rfind('\n').map_or(0, |at| at + 1);
    let mut brackets = Vec::new();
    let mut found = None;
    let mut escaped = false;
    let mut bang = false;
    for (at, c) in (line..caret).zip(text.as_bytes()[line..caret].iter().copied()) {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            b'\\' => escaped = true,
            b'[' => {
                brackets.push((at, bang));
                if bang {
                    found = Some(Trigger {
                        kind: Kind::ImageLabel,
                        start: at - 1,
                        label: at + 1..at + 1,
                        query: at + 1..caret,
                    });
                }
            }
            b']' => {
                if let Some((open, image)) = brackets.pop()
                    && text.as_bytes().get(at + 1) == Some(&b'(')
                    && at + 2 <= caret
                {
                    found = Some(Trigger {
                        kind: if image {
                            Kind::ImageDestination
                        } else {
                            Kind::FileDestination
                        },
                        start: open - usize::from(image),
                        label: open + 1..at,
                        query: at + 2..caret,
                    });
                }
            }
            _ => {}
        }
        bang = c == b'!';
    }
    let found = found?;
    (found.kind.keeps_query(&text[found.query.clone()]) && !in_code_or_link(text, &found))
        .then_some(found)
}

fn in_code_or_link(text: &str, trigger: &Trigger) -> bool {
    let at = trigger.start;
    let delimiter = trigger.query.start - 1;
    let mut pending = false;
    for (event, range) in Parser::new(text).into_offset_iter() {
        if range.start > delimiter {
            break;
        }
        match event {
            Event::Code(_)
            | Event::Start(Tag::CodeBlock(_) | Tag::Link { .. } | Tag::Image { .. })
                if range.contains(&at) || range.contains(&delimiter) =>
            {
                return true;
            }
            // The parser emits an unmatched run as literal text. Treat it
            // as an opening delimiter while the user is still typing.
            Event::Text(_)
                if range.end <= at
                    && text[range.clone()].starts_with('`')
                    && text[range.clone()].bytes().all(|b| b == b'`')
                    && text[..range.start]
                        .bytes()
                        .rev()
                        .take_while(|&b| b == b'\\')
                        .count()
                        % 2
                        == 0 =>
            {
                pending = true;
            }
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item)
                if range.end <= at =>
            {
                pending = false
            }
            _ => {}
        }
    }
    pending
}

fn image_file(path: &Path, is_file: bool) -> bool {
    is_file && is_preview_image(path)
}

pub fn allows(kind: Kind, path: &Path, is_file: bool) -> bool {
    !kind.image() || image_file(path, is_file)
}

/// Rank existing stash entries by filename using the drawer's matcher.
/// The iterator is in stash order, oldest first; `is_file` excludes
/// directories from image completion, even if their names end in .png.
pub fn candidates<'a>(
    stash: impl DoubleEndedIterator<Item = (usize, &'a Path, bool)>,
    kind: Kind,
    query: &str,
) -> Vec<usize> {
    let entries = stash
        .rev()
        .filter(|&(_, path, is_file)| allows(kind, path, is_file));
    if query.trim().is_empty() {
        return entries.map(|(i, _, _)| i).collect();
    }
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buf = Vec::new();
    let mut scored: Vec<_> = entries
        .filter_map(|(i, path, _)| {
            let name = bar::name(path);
            let name = Utf32Str::new(&name, &mut buf);
            pattern.score(name, &mut matcher).map(|score| (score, i))
        })
        .collect();
    scored.sort_by_key(|&(score, _)| std::cmp::Reverse(score));
    scored.into_iter().map(|(_, i)| i).collect()
}

/// The edit to apply atomically. `path` is the original stash entry, so
/// relative entries stay relative to the note and absolute ones are URIs.
pub fn replacement(text: &str, trigger: &Trigger, path: &Path) -> (Range<usize>, String) {
    (
        trigger.start..trigger.query.end,
        link(path, &text[trigger.label.clone()], trigger.kind.image()),
    )
}

/// The links for a drop from the note's own stash, in drag order.
pub fn dropped_links<'a>(files: impl Iterator<Item = (&'a Path, bool)>) -> String {
    files
        .map(|(path, is_file)| link(path, "", image_file(path, is_file)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn link(path: &Path, label: &str, image: bool) -> String {
    let label = if label.is_empty() {
        let name = if image {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        } else {
            None
        };
        let name = name.unwrap_or_else(|| bar::name(path));
        files::label(&name.replace(char::is_control, " ")).replace('&', "&amp;")
    } else {
        label.to_owned()
    };
    let image = if image { "!" } else { "" };
    let dest = destination(path);
    format!("{image}[{label}]({dest})")
}

fn destination(path: &Path) -> String {
    if path.is_absolute() {
        // CommonMark expands character references even inside <...>.
        return format!("<{}>", file_uri(path).replace('&', "%26"));
    }
    let raw = path.as_os_str().to_str();
    let encoded;
    let path = match raw {
        Some(s) if !s.contains(char::is_control) => s,
        _ => {
            encoded = file_uri(&Path::new("/").join(path));
            &encoded["file:///".len()..]
        }
    };
    // A leading '#' or a colon in the first component isn't a local
    // relative path to a Markdown reader without an explicit './'.
    let prefix = if path.starts_with('#') || path.split('/').next().is_some_and(|s| s.contains(':'))
    {
        "./"
    } else {
        ""
    };
    if path.contains(|c: char| {
        c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '\\' | '&')
    }) {
        let mut dest = format!("<{prefix}");
        for c in path.chars() {
            if matches!(c, '<' | '>' | '\\' | '&') {
                dest.push('\\');
            }
            dest.push(c);
        }
        dest.push('>');
        dest
    } else {
        format!("{prefix}{path}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triggers_at_images_and_link_destinations() {
        for (text, kind, label, query) in [
            ("see ![sc", Kind::ImageLabel, "", "sc"),
            ("[the scan](sc", Kind::FileDestination, "the scan", "sc"),
            ("![x](sc", Kind::ImageDestination, "x", "sc"),
            ("[](sc", Kind::FileDestination, "", "sc"),
            ("![](", Kind::ImageDestination, "", ""),
            (
                "é [nested [label] \\]](",
                Kind::FileDestination,
                "nested [label] \\]",
                "",
            ),
        ] {
            let t = trigger(text, text.len()).unwrap();
            assert_eq!(t.kind, kind, "{text}");
            assert_eq!(&text[t.label], label);
            assert_eq!(&text[t.query], query);
        }
    }

    #[test]
    fn no_trigger_in_code_or_ordinary_brackets() {
        for text in [
            "[",
            "[[sc",
            "- [ ]",
            "[label][ref]",
            "text ](",
            "\\![sc",
            "[label]\\(sc",
            "`![scan",
            "``![scan",
            "    ![scan",
            "```md\n![scan",
            "~~~\n[x](sc",
            "![sc]",
            "[x](sc)",
            "![sc\n",
            "[x](sc\n",
        ] {
            assert_eq!(trigger(text, text.len()), None, "{text}");
        }
        assert_eq!(trigger("`![scan`", 7), None);
        assert_eq!(trigger("[x](scan)", 6), None);
        for text in ["`code` ![sc", "\\` ![sc", "```md\nhi\n```\n![sc"] {
            assert!(trigger(text, text.len()).is_some(), "{text}");
        }
    }

    #[test]
    fn rank_names_newest_first_among_ties() {
        let stash = [
            "scan.png",
            "docs/scan.pdf",
            "work/scan.png",
            "animation.GIF",
            "scan.svg",
        ];
        let get = || {
            stash
                .iter()
                .enumerate()
                .map(|(i, s)| (i, Path::new(s), i != 4))
        };
        assert_eq!(candidates(get(), Kind::ImageLabel, ""), [3, 2, 0]);
        assert_eq!(candidates(get(), Kind::ImageDestination, "ScN"), [2, 0]);
        assert_eq!(candidates(get(), Kind::FileDestination, "pdf"), [1]);
        assert!(candidates(get(), Kind::FileDestination, "docs/").is_empty());
        assert!(candidates(std::iter::empty(), Kind::FileDestination, "").is_empty());
    }

    #[test]
    fn acceptance_keeps_or_fills_the_label_and_preserves_surrounding_text() {
        for (text, caret, path, expected) in [
            (
                "see ![sc, then",
                8,
                "../.files/scan.png",
                "see ![scan](../.files/scan.png), then",
            ),
            (
                "[the *scan*](sc",
                15,
                "/home/me/scan 1.pdf",
                "[the *scan*](<file:///home/me/scan%201.pdf>)",
            ),
            (
                "![my alt](sc",
                12,
                "../scan 1.png",
                "![my alt](<../scan 1.png>)",
            ),
            ("[](", 3, "a [b].pdf", "[a \\[b\\].pdf](<a [b].pdf>)"),
            ("![](", 4, "shot.gif", "![shot](shot.gif)"),
        ] {
            let t = trigger(text, caret).unwrap();
            let (range, link) = replacement(text, &t, Path::new(path));
            let mut got = text.to_owned();
            let caret = range.start + link.len();
            got.replace_range(range, &link);
            assert_eq!(got, expected);
            assert_eq!(&got[caret - 1..caret], ")");
            assert_eq!(crate::markdown::parse(&got, 0).links.len(), 1);
        }
    }

    #[test]
    fn dragged_files_insert_in_order_at_the_drop_point() {
        let dragged = [
            ("../.files/scan [1].png", true),
            ("/tmp/report & notes.pdf", true),
            ("albums/directory.png", false),
        ];
        let links = dropped_links(
            dragged
                .into_iter()
                .map(|(path, file)| (Path::new(path), file)),
        );
        assert_eq!(
            links,
            "![scan \\[1\\]](<../.files/scan [1].png>)\n\
             [report &amp; notes.pdf](<file:///tmp/report%20%26%20notes.pdf>)\n\
             [directory.png](albums/directory.png)"
        );
        assert_eq!(crate::markdown::parse(&links, 0).links.len(), 3);

        let body = "café: \n\nnext";
        let mut editor = crate::editor::Editor::new(body);
        editor.set_caret("café: \n".len(), false);
        editor.paste(&links);
        assert_eq!(editor.text(), format!("café: \n{links}\nnext"));
        assert_eq!(editor.caret(), "café: \n".len() + links.len());
        assert!(editor.undo());
        assert_eq!(editor.text(), body);
    }
}
