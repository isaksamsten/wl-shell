//! One note: a markdown file with an optional TOML frontmatter between
//! `+++` lines at its very start. Pure, unit tested.
//!
//! ```markdown
//! +++
//! apps  = ["firefox"]
//! color = "yellow"
//! +++
//! # Release checklist
//! - [ ] bump the version
//! ```
//!
//! The title is the body's: a heading on its first line that isn't blank.
//!
//! Every key is optional, and a file without a frontmatter is a note too:
//! a global one, in the default color. Unknown keys are kept. A
//! frontmatter that doesn't parse leaves the note global (with the error
//! in `Note::error`), and `set` refuses to touch it. Smaller problems (bad
//! globs, colors, due dates or file entries) are `Note::warnings`.
//!
//! `set` edits the frontmatter with `toml_edit`, so comments, key order and
//! formatting survive, and never touches the body. The line endings of the
//! file (LF or CRLF) are kept.

use std::fmt::Write as _;
use std::ops::Range;
use std::path::{Path, PathBuf};

use toml_edit::{Array, Document, DocumentMut, Item, TableLike, Value};

use crate::due::Due;
use crate::matcher::{Matcher, Window};

/// The paper colors every program knows by name.
pub const PRESETS: [&str; 8] = [
    "yellow", "orange", "pink", "purple", "blue", "green", "gray", "white",
];

/// A note's `color`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    /// One of `PRESETS`.
    Preset(&'static str),
    /// `#rrggbb`, as 0xRRGGBB.
    Rgb(u32),
}

impl Color {
    pub fn parse(s: &str) -> Result<Self, String> {
        if let Some(name) = PRESETS.iter().find(|p| **p == s) {
            return Ok(Color::Preset(name));
        }
        if let Some(hex) = s.strip_prefix('#')
            && hex.len() == 6
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
            && let Ok(v) = u32::from_str_radix(hex, 16)
        {
            return Ok(Color::Rgb(v));
        }
        Err(format!(
            "color '{s}': expected #rrggbb or one of {}",
            PRESETS.join(", ")
        ))
    }
}

/// What the frontmatter says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meta {
    /// `apps` and `match`, in that order.
    pub matchers: Vec<Matcher>,
    pub tags: Vec<String>,
    pub color: Option<Color>,
    /// When the note is due, if it says.
    pub due: Option<Due>,
    /// Stashed paths, oldest first. Relative paths are stored as written.
    pub files: Vec<PathBuf>,
    /// `desktop = true`: while archived, it shows on the desktop
    /// (wl-wallpaper's `notes` widget).
    pub desktop: bool,
}

impl Meta {
    /// Shown everywhere: it names no app, window or tag.
    pub fn global(&self) -> bool {
        self.matchers.is_empty() && self.tags.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Note {
    /// The whole file.
    source: String,
    /// The frontmatter's TOML (between the fences), if it has one.
    front: Option<Range<usize>>,
    /// Where the body starts.
    body: usize,
    pub meta: Meta,
    /// Why the frontmatter doesn't parse; the note is global then.
    pub error: Option<String>,
    /// Parts of the frontmatter that were left out, such as invalid globs,
    /// colors, due dates or file entries.
    pub warnings: Vec<String>,
}

/// Where the parts of a file are.
enum Split {
    /// No frontmatter: all body.
    None,
    /// An opening fence without a closing one.
    Unterminated,
    Front {
        toml: Range<usize>,
        body: usize,
    },
}

/// The byte ranges of `s`'s lines from `start`: (line, without its line
/// break).
fn lines(s: &str, start: usize) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut at = start;
    std::iter::from_fn(move || {
        if at >= s.len() {
            return None;
        }
        let end = s[at..].find('\n').map_or(s.len(), |i| at + i + 1);
        let line = at..end;
        at = end;
        Some(line)
    })
}

/// Whether the line is a `+++` fence (trailing blanks and CR allowed).
fn fence(line: &str) -> bool {
    line.trim_end_matches(['\n', '\r', ' ', '\t']) == "+++"
}

fn split(s: &str) -> Split {
    let start = if s.starts_with('\u{feff}') { 3 } else { 0 };
    let mut lines = lines(s, start);
    match lines.next() {
        Some(first) if fence(&s[first.clone()]) => {
            for line in lines {
                if fence(&s[line.clone()]) {
                    return Split::Front {
                        toml: first.end..line.start,
                        body: line.end,
                    };
                }
            }
            Split::Unterminated
        }
        _ => Split::None,
    }
}

impl Note {
    /// Parse a file's text. Never fails: what doesn't parse is reported in
    /// `error` and `warnings`.
    pub fn parse(source: impl Into<String>) -> Self {
        let source = source.into();
        let mut note = Note {
            source,
            ..Default::default()
        };
        match split(&note.source) {
            Split::None => {
                note.body = if note.source.starts_with('\u{feff}') {
                    3
                } else {
                    0
                };
            }
            Split::Unterminated => {
                note.error = Some("frontmatter: no closing +++ line".into());
            }
            Split::Front { toml, body } => {
                note.body = body;
                match parse_meta(&note.source[toml.clone()]) {
                    Ok((meta, warnings)) => {
                        note.meta = meta;
                        note.warnings = warnings;
                    }
                    Err(e) => note.error = Some(e),
                }
                note.front = Some(toml);
            }
        }
        note
    }

    /// The whole file.
    pub fn text(&self) -> &str {
        &self.source
    }

    /// The markdown after the frontmatter.
    pub fn body(&self) -> &str {
        &self.source[self.body..]
    }

    /// The frontmatter's TOML, if it has one.
    pub fn frontmatter(&self) -> Option<&str> {
        self.front.clone().map(|r| &self.source[r])
    }

    /// Whether `at` is in the leading frontmatter, even if it is unfinished.
    pub fn in_frontmatter(source: &str, at: usize) -> bool {
        match split(source) {
            Split::None => false,
            Split::Unterminated => true,
            Split::Front { body, .. } => at < body,
        }
    }

    /// Whether to warn about it: its frontmatter doesn't parse, or parts
    /// of it.
    pub fn troubled(&self) -> bool {
        self.error.is_some() || !self.warnings.is_empty()
    }

    /// Shown for every window, and without one.
    pub fn global(&self) -> bool {
        self.meta.global()
    }

    /// Whether the note belongs to `window`: it is global, or one of its
    /// matchers matches. With no window, only global notes do.
    pub fn matches(&self, window: Option<&Window>) -> bool {
        self.global() || window.is_some_and(|w| self.meta.matchers.iter().any(|m| m.matches(w)))
    }

    /// The title: the text of the heading on the body's first line that
    /// isn't blank, if it is one.
    pub fn title(&self) -> Option<&str> {
        heading(self.body())
    }

    /// When the note is due, if its `due` is a date or datetime.
    pub fn due(&self) -> Option<Due> {
        self.meta.due
    }

    /// The title, or `name` (the file's) without one.
    pub fn title_or<'a>(&'a self, name: &'a str) -> &'a str {
        self.title().unwrap_or(name)
    }

    /// Whether the file breaks its lines with CRLF.
    fn crlf(&self) -> bool {
        self.source
            .find('\n')
            .is_some_and(|i| self.source[..i].ends_with('\r'))
    }

    /// Set the frontmatter's `key` to `value`, or remove it (None), in
    /// place: everything else in the file stays as it is. A file without
    /// a frontmatter gets one; one left empty goes. Fails if the
    /// frontmatter doesn't parse.
    pub fn set(&mut self, key: &str, value: Option<Item>) -> Result<(), String> {
        self.edit(|doc| {
            match value {
                // A new value keeps the old one's comment and spacing.
                Some(Item::Value(mut v)) => {
                    if let Some(old) = doc.get(key).and_then(Item::as_value) {
                        *v.decor_mut() = old.decor().clone();
                    }
                    doc[key] = Item::Value(v);
                }
                Some(v) => doc[key] = v,
                None => {
                    doc.remove(key);
                }
            }
            Ok(())
        })
    }

    /// `set` with a plain value: a string, a number, an array, ….
    pub fn set_value(
        &mut self,
        key: &str,
        value: impl Into<toml_edit::Value>,
    ) -> Result<(), String> {
        self.set(key, Some(toml_edit::value(value)))
    }

    /// Edit the frontmatter with `f`, in place (see `set`).
    pub fn edit(
        &mut self,
        f: impl FnOnce(&mut DocumentMut) -> Result<(), String>,
    ) -> Result<(), String> {
        if let Some(e) = &self.error {
            return Err(format!("not editing a broken frontmatter: {e}"));
        }
        let nl = if self.crlf() { "\r\n" } else { "\n" };
        let bom = if self.source.starts_with('\u{feff}') {
            "\u{feff}"
        } else {
            ""
        };
        let mut doc = match self.frontmatter() {
            Some(toml) => toml.parse::<DocumentMut>().map_err(|e| e.to_string())?,
            None => DocumentMut::new(),
        };
        f(&mut doc)?;
        let mut front = doc.to_string().replace("\r\n", "\n");
        if nl != "\n" {
            front = front.replace('\n', nl);
        }
        let body = self.body();
        let text = if front.trim().is_empty() {
            format!("{bom}{body}")
        } else {
            if !front.ends_with('\n') {
                front.push_str(nl);
            }
            if let Some(range) = &self.front {
                let opening = &self.source[..range.start];
                let closing = &self.source[range.end..self.body];
                format!("{opening}{front}{closing}{body}")
            } else {
                format!("{bom}+++{nl}{front}+++{nl}{body}")
            }
        };
        *self = Note::parse(text);
        Ok(())
    }

    /// Set the frontmatter's `due` (None: remove it), keeping everything
    /// else as it is.
    pub fn set_due(&mut self, due: Option<toml_edit::Datetime>) -> Result<(), String> {
        self.set("due", due.map(toml_edit::value))
    }

    /// Set `desktop = true`, or remove the key (false), keeping everything
    /// else as it is.
    pub fn set_desktop(&mut self, on: bool) -> Result<(), String> {
        self.set("desktop", on.then(|| toml_edit::value(true)))
    }

    /// Add paths to the stash. Paths already present move to the end, in
    /// the order given. Paths need not exist and are not resolved here.
    pub fn add_files(&mut self, paths: &[PathBuf]) -> Result<(), String> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut files = self.meta.files.clone();
        for path in paths {
            files.retain(|file| file != path);
            files.push(path.clone());
        }
        self.set_files(&files)
    }

    /// Remove paths from the stash, not from the body or the filesystem.
    pub fn remove_files(&mut self, paths: &[PathBuf]) -> Result<(), String> {
        if paths.is_empty() {
            return Ok(());
        }
        let files: Vec<_> = self
            .meta
            .files
            .iter()
            .filter(|file| !paths.contains(file))
            .cloned()
            .collect();
        if self.error.is_none() && files.len() == self.meta.files.len() {
            return Ok(());
        }
        self.set_files(&files)
    }

    /// Replace the stash with this ordered list, leaving the body alone.
    pub fn set_files(&mut self, files: &[PathBuf]) -> Result<(), String> {
        self.edit(|doc| {
            let old = doc
                .get("files")
                .map(|item| item.as_array().ok_or("files: expected a list of paths"))
                .transpose()?;
            let comments = old.map(array_comments).unwrap_or_default();
            if files.is_empty() {
                return remove_files_key(doc, &comments);
            }

            let mut array = Array::new();
            if let Some(old) = old {
                *array.decor_mut() = old.decor().clone();
            }
            let multiline = files.len() > 1;
            for path in files {
                let mut value = file_value(path)?;
                if multiline {
                    value.decor_mut().set_prefix("\n  ");
                }
                array.push_formatted(value);
            }
            if multiline {
                array.set_trailing_comma(true);
                array.set_trailing("\n");
            }
            doc["files"] = toml_edit::value(array);
            // Keep comments from inside the array even when it becomes inline.
            if !comments.is_empty()
                && let Some(mut key) = doc.key_mut("files")
            {
                let decor = key.leaf_decor_mut();
                let prefix = decor.prefix().and_then(|s| s.as_str()).unwrap_or("");
                let (above, indent) = prefix.split_at(prefix.rfind('\n').map_or(0, |i| i + 1));
                decor.set_prefix(format!("{above}{comments}{indent}"));
            }
            Ok(())
        })
    }

    /// Whether one of the note's own matchers matches `window`: it is
    /// pinned to it.
    pub fn pinned_to(&self, window: &Window) -> bool {
        self.meta.matchers.iter().any(|m| m.matches(window))
    }

    /// Whether `unpin(window)` would leave the note global.
    pub fn unpin_leaves_global(&self, window: &Window) -> bool {
        self.meta.tags.is_empty() && self.meta.matchers.iter().all(|m| m.matches(window))
    }

    /// Pin the note to `window`'s app (its app ID, as is, added to
    /// `apps`), or with `exact` to this very window (a `match` table with
    /// its app ID and title, as they are).
    pub fn pin(&mut self, window: &Window, exact: bool) -> Result<(), String> {
        if window.app_id.is_empty() {
            return Err("the window has no app ID".into());
        }
        let app = crate::matcher::escape(&window.app_id);
        if !exact {
            return self.edit(|doc| {
                if !doc.contains_key("apps") {
                    doc["apps"] = toml_edit::value(toml_edit::Array::new());
                }
                let apps = (doc.get_mut("apps").and_then(Item::as_array_mut))
                    .ok_or("apps: expected a list")?;
                if !apps.iter().any(|v| v.as_str() == Some(app.as_str())) {
                    apps.push(app);
                }
                Ok(())
            });
        }
        let title = crate::matcher::escape(&window.title);
        self.edit(|doc| {
            let item = doc
                .entry("match")
                .or_insert_with(|| Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
            if let Some(aot) = item.as_array_of_tables_mut() {
                let mut table = toml_edit::Table::new();
                table["app"] = toml_edit::value(app);
                table["title"] = toml_edit::value(title);
                aot.push(table);
            } else if let Some(array) = item.as_array_mut() {
                let mut table = toml_edit::InlineTable::new();
                table.insert("app", app.into());
                table.insert("title", title.into());
                array.push(table);
            } else {
                return Err("match: expected a list of tables".into());
            }
            Ok(())
        })
    }

    /// Remove each of the note's own matchers that matches `window`, from
    /// `apps` and `match`. A key left empty goes; a note left without
    /// matchers (or tags) is global.
    pub fn unpin(&mut self, window: &Window) -> Result<(), String> {
        let app_matches = |v: &toml_edit::Value| {
            v.as_str()
                .is_some_and(|s| Matcher::new(Some(s), None).0.matches(window))
        };
        let table_matches = |t: &dyn TableLike| {
            let get = |k: &str| t.get(k).and_then(Item::as_str);
            Matcher::new(get("app"), get("title")).0.matches(window)
        };
        self.edit(|doc| {
            if let Some(apps) = doc.get_mut("apps").and_then(Item::as_array_mut) {
                apps.retain(|v| !app_matches(v));
                if apps.is_empty() {
                    doc.remove("apps");
                }
            }
            let empty = match doc.get_mut("match") {
                Some(item) => {
                    if let Some(aot) = item.as_array_of_tables_mut() {
                        aot.retain(|t| !table_matches(t));
                        aot.is_empty()
                    } else if let Some(array) = item.as_array_mut() {
                        array.retain(|v| !v.as_inline_table().is_some_and(|t| table_matches(t)));
                        array.is_empty()
                    } else {
                        false
                    }
                }
                None => false,
            };
            if empty {
                doc.remove("match");
            }
            Ok(())
        })
    }
}

/// Use a single-line TOML string even for a path containing a newline.
fn file_value(path: &Path) -> Result<Value, String> {
    let path = path.to_str().ok_or("files: path is not valid UTF-8")?;
    let mut quoted = String::from("\"");
    for c in path.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            c if c.is_ascii_control() => write!(quoted, "\\u{:04X}", u32::from(c)).unwrap(),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())
}

/// The array is reformatted on write; save its interior comments first.
fn array_comments(array: &Array) -> String {
    let mut comments = String::new();
    for whitespace in array
        .iter()
        .flat_map(|v| [v.decor().prefix(), v.decor().suffix()])
        .flatten()
        .chain(std::iter::once(array.trailing()))
    {
        for line in whitespace.as_str().unwrap_or("").lines() {
            if line.trim_start().starts_with('#') {
                comments.push_str(line);
                comments.push('\n');
            }
        }
    }
    comments
}

/// Removing a TOML key normally takes its leading and inline comments
/// with it. Use the key and value spans to leave them where the key was.
fn remove_files_key(doc: &mut DocumentMut, comments: &str) -> Result<(), String> {
    let mut text = doc.to_string();
    let parsed = Document::parse(text.as_str()).map_err(|e| e.to_string())?;
    let key = parsed.key("files").and_then(|k| k.span());
    let value = parsed.get("files").and_then(Item::span);
    let (Some(key), Some(value)) = (key, value) else {
        return Err("files: could not locate the stash in the frontmatter".into());
    };
    let start = text[..key.start].rfind('\n').map_or(0, |i| i + 1);
    let end = text[value.end..]
        .find('\n')
        .map_or(text.len(), |i| value.end + i + 1);
    let mut replacement = comments.to_owned();
    let suffix = text[value.end..end].trim_start_matches([' ', '\t']);
    if suffix.starts_with('#') {
        replacement.push_str(&text[start..key.start]);
        replacement.push_str(suffix);
    }
    text.replace_range(start..end, &replacement);
    *doc = text.parse::<DocumentMut>().map_err(|e| e.to_string())?;
    Ok(())
}

/// The text of the ATX heading (`# Title`) on `body`'s first line that
/// isn't blank, if it is one.
fn heading(body: &str) -> Option<&str> {
    let line = body.lines().find(|l| !l.trim().is_empty())?;
    let t = line.trim_start();
    if line.len() - t.len() > 3 {
        return None;
    }
    let hashes = t.bytes().take_while(|b| *b == b'#').count();
    let rest = &t[hashes..];
    if !(1..=6).contains(&hashes) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let text = rest.trim_end();
    let before_hashes = text.trim_end_matches('#');
    let text = if before_hashes.ends_with([' ', '\t']) {
        before_hashes
    } else {
        text
    };
    Some(text.trim()).filter(|t| !t.is_empty())
}

/// The frontmatter's keys, and the warnings about parts left out.
fn parse_meta(toml: &str) -> Result<(Meta, Vec<String>), String> {
    let doc: DocumentMut = toml.parse().map_err(|e: toml_edit::TomlError| {
        // The frontmatter starts on the file's second line.
        let line = e
            .span()
            .map(|s| toml[..s.start.min(toml.len())].matches('\n').count() + 2);
        let message = e.message().trim_end();
        match line {
            Some(line) => format!("frontmatter, line {line}: {message}"),
            None => format!("frontmatter: {message}"),
        }
    })?;
    let mut meta = Meta::default();
    let mut warnings = Vec::new();
    if let Some(item) = doc.get("apps") {
        for app in strings(item, "apps")? {
            let (m, errors) = Matcher::new(Some(&app), None);
            warnings.extend(errors.into_iter().map(|e| format!("apps: {e}")));
            meta.matchers.push(m);
        }
    }
    if let Some(item) = doc.get("match") {
        for table in tables(item)? {
            let get = |key: &str| -> Result<Option<String>, String> {
                (table.get(key))
                    .map(|i| string(i, &format!("match.{key}")))
                    .transpose()
            };
            let (app, title) = (get("app")?, get("title")?);
            if let Some((key, _)) = table.iter().find(|(k, _)| !["app", "title"].contains(k)) {
                return Err(format!(
                    "match: unknown key '{key}' (expected app or title)"
                ));
            }
            if app.is_none() && title.is_none() {
                return Err("match: a matcher needs app or title".into());
            }
            let (m, errors) = Matcher::new(app.as_deref(), title.as_deref());
            warnings.extend(errors.into_iter().map(|e| format!("match: {e}")));
            meta.matchers.push(m);
        }
    }
    if let Some(item) = doc.get("tags") {
        meta.tags = strings(item, "tags")?;
    }
    if let Some(item) = doc.get("color") {
        match Color::parse(string(item, "color")?.trim()) {
            Ok(c) => meta.color = Some(c),
            Err(e) => warnings.push(e),
        }
    }
    if let Some(item) = doc.get("due") {
        match item
            .as_datetime()
            .ok_or(())
            .and_then(|dt| Due::from_datetime(dt).map_err(|_| ()))
        {
            Ok(due) => meta.due = Some(due),
            Err(()) => warnings.push(
                "due: expected a date or datetime, such as 2026-11-20 or 2026-11-20T09:00".into(),
            ),
        }
    }
    if let Some(item) = doc.get("desktop") {
        match item.as_bool() {
            Some(on) => meta.desktop = on,
            None => warnings.push("desktop: expected true or false".into()),
        }
    }
    if let Some(item) = doc.get("files") {
        if let Some(array) = item.as_array() {
            for (i, value) in array.iter().enumerate() {
                if let Some(path) = value.as_str() {
                    meta.files.push(PathBuf::from(path));
                } else {
                    warnings.push(format!("files: entry {} is not a string", i + 1));
                }
            }
        } else {
            warnings.push("files: expected a list of paths".into());
        }
    }
    Ok((meta, warnings))
}

fn string(item: &Item, key: &str) -> Result<String, String> {
    (item.as_str())
        .map(String::from)
        .ok_or_else(|| format!("{key}: expected a string"))
}

fn strings(item: &Item, key: &str) -> Result<Vec<String>, String> {
    let wrong = || format!("{key}: expected a list of strings");
    let array = item.as_array().ok_or_else(wrong)?;
    (array.iter())
        .map(|v| v.as_str().map(String::from).ok_or_else(wrong))
        .collect()
}

/// `[[match]]` tables, or `match = [{ … }, …]`.
fn tables(item: &Item) -> Result<Vec<&dyn TableLike>, String> {
    let wrong = || "match: expected a list of tables".to_string();
    if let Some(aot) = item.as_array_of_tables() {
        return Ok(aot.iter().map(|t| t as &dyn TableLike).collect());
    }
    let array = item.as_array().ok_or_else(wrong)?;
    (array.iter())
        .map(|v| {
            v.as_inline_table()
                .map(|t| t as &dyn TableLike)
                .ok_or_else(wrong)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(app: &str, title: &str) -> Window {
        Window::new(app, title)
    }

    #[test]
    fn without_frontmatter() {
        let n = Note::parse("# Groceries\n- milk\n");
        assert!(n.error.is_none() && n.frontmatter().is_none());
        assert!(n.global());
        assert_eq!(n.body(), "# Groceries\n- milk\n");
        assert_eq!(n.title(), Some("Groceries"));
        assert!(n.matches(None));
        assert!(n.matches(Some(&w("firefox", ""))));
        assert_eq!(Note::parse("").body(), "");
        assert_eq!(Note::parse("text").title_or("name"), "name");
    }

    #[test]
    fn with_frontmatter() {
        let n = Note::parse("+++\napps = [\"firefox\"]\ncolor = \"pink\"\n+++\n# Release\nbody\n");
        assert!(n.error.is_none(), "{:?}", n.error);
        assert_eq!(n.title(), Some("Release"));
        assert_eq!(n.meta.color, Some(Color::Preset("pink")));
        assert_eq!(n.body(), "# Release\nbody\n");
        assert!(!n.global());
        assert!(n.matches(Some(&w("firefox", "x"))));
        assert!(!n.matches(Some(&w("foot", "x"))));
        assert!(!n.matches(None));
    }

    #[test]
    fn match_tables() {
        let n = Note::parse(
            "+++\n[[match]]\napp = \"foot\"\ntitle = \"*wl-shell*\"\n\n[[match]]\ntitle = \"*Jira*\"\n+++\n",
        );
        assert!(n.error.is_none(), "{:?}", n.error);
        assert_eq!(n.meta.matchers.len(), 2);
        assert!(n.matches(Some(&w("foot", "~/projects/wl-shell"))));
        assert!(!n.matches(Some(&w("foot", "~/projects/other"))));
        assert!(n.matches(Some(&w("firefox", "JIRA-12 - jira"))));
        let inline = Note::parse("+++\nmatch = [{ app = \"foot\" }]\n+++\n");
        assert!(inline.matches(Some(&w("foot", ""))));
    }

    #[test]
    fn broken_frontmatter_is_a_global_note() {
        let n = Note::parse("+++\napps = [\"firefox\"\ncolor = \"pink\"\n+++\nbody\n");
        let e = n.error.as_deref().unwrap();
        assert!(e.starts_with("frontmatter, line "), "{e}");
        assert!(n.global() && n.troubled());
        assert_eq!(n.meta, Meta::default());
        assert_eq!(n.body(), "body\n");
        // Wrong types and unknown matcher keys break it too.
        for bad in [
            "apps = \"firefox\"",
            "color = 3",
            "[[match]]\napps = \"x\"",
            "[[match]]",
            "match = 1",
        ] {
            let n = Note::parse(format!("+++\n{bad}\n+++\n"));
            assert!(n.error.is_some(), "{bad}");
            assert!(n.global(), "{bad}");
        }
        // No closing fence: all body.
        let n = Note::parse("+++\ntitle = \"x\"\nbody\n");
        assert!(n.error.is_some());
        assert_eq!(n.body(), "+++\ntitle = \"x\"\nbody\n");
    }

    #[test]
    fn small_problems_are_warnings() {
        let n = Note::parse("+++\napps = [\"fire[fox\", \"foot\"]\ncolor = \"teal\"\n+++\n");
        assert!(n.error.is_none());
        assert_eq!(n.warnings.len(), 2, "{:?}", n.warnings);
        assert_eq!(n.meta.color, None);
        // The broken glob never matches, the other still does.
        assert!(n.matches(Some(&w("foot", ""))));
        assert!(!n.matches(Some(&w("fire[fox", ""))));
        assert!(!n.global());
        assert_eq!(
            Note::parse("+++\ncolor = \"#A0b0C0\"\n+++\n").meta.color,
            Some(Color::Rgb(0xa0b0c0))
        );
    }

    #[test]
    fn tags_alone_are_not_global() {
        let n = Note::parse("+++\ntags = [\"browser\"]\n+++\n");
        assert!(!n.global());
        assert!(!n.matches(Some(&w("firefox", ""))));
    }

    #[test]
    fn crlf() {
        let n = Note::parse("+++\r\ntitle = \"Win\"\r\napps = [\"a\"]\r\n+++\r\n# Win\r\nbody\r\n");
        assert!(n.error.is_none(), "{:?}", n.error);
        assert_eq!(n.title(), Some("Win"));
        assert_eq!(n.body(), "# Win\r\nbody\r\n");
        let mut n = n;
        n.set_value("color", "blue").unwrap();
        assert_eq!(
            n.text(),
            "+++\r\ntitle = \"Win\"\r\napps = [\"a\"]\r\ncolor = \"blue\"\r\n+++\r\n# Win\r\nbody\r\n"
        );
    }

    #[test]
    fn fences_in_the_body_are_body() {
        let n = Note::parse("+++\ntitle = \"a\"\n+++\nfirst\n+++\nsecond\n");
        assert!(n.error.is_none());
        assert_eq!(n.body(), "first\n+++\nsecond\n");
        // Only a fence on the first line opens a frontmatter.
        let n = Note::parse("text\n+++\ntitle = \"a\"\n+++\n");
        assert!(n.frontmatter().is_none() && n.error.is_none());
        assert_eq!(n.title(), None);
        // A fence with trailing blanks still is one.
        let n = Note::parse("+++  \ntitle = \"a\"\n+++\t\nb");
        assert!(n.frontmatter().is_some());
        assert_eq!(n.body(), "b");
    }

    #[test]
    fn set_keeps_comments_order_and_unknown_keys() {
        let text = "+++\n# who reads this\ntitle = \"T\"   # the title\nmine = { a = 1 }\napps = [\"firefox\"]\n+++\n# Body\n\n- [ ] x\n";
        let mut n = Note::parse(text);
        n.set_value("color", "green").unwrap();
        assert_eq!(
            n.text(),
            "+++\n# who reads this\ntitle = \"T\"   # the title\nmine = { a = 1 }\napps = [\"firefox\"]\ncolor = \"green\"\n+++\n# Body\n\n- [ ] x\n"
        );
        assert_eq!(n.meta.color, Some(Color::Preset("green")));
        n.set_value("color", "#112233").unwrap();
        assert!(n.text().contains("color = \"#112233\"\n"));
        n.set("color", None).unwrap();
        assert_eq!(n.text(), text);
        let mut apps = toml_edit::Array::new();
        apps.push("firefox");
        apps.push("foot");
        n.set_value("apps", apps).unwrap();
        assert!(n.matches(Some(&w("foot", ""))));
        n.set_value("title", "New").unwrap();
        assert!(
            n.text().contains("title = \"New\"   # the title\n"),
            "{}",
            n.text()
        );
        assert!(n.text().ends_with("+++\n# Body\n\n- [ ] x\n"));
    }

    #[test]
    fn recolor_keeps_the_colors_inline_comment() {
        let mut note = Note::parse("+++\n# paper\ncolor  =  '#112233'  # keep\n+++\nExact body\n");
        note.set_value("color", "pink").unwrap();
        assert_eq!(
            note.text(),
            "+++\n# paper\ncolor  =  \"pink\"  # keep\n+++\nExact body\n"
        );
    }

    #[test]
    fn set_adds_and_drops_the_frontmatter() {
        let mut n = Note::parse("just text\n");
        n.set_value("color", "blue").unwrap();
        assert_eq!(n.text(), "+++\ncolor = \"blue\"\n+++\njust text\n");
        n.set("color", None).unwrap();
        assert_eq!(n.text(), "just text\n");
        let mut n = Note::parse("\u{feff}text");
        n.set_value("color", "blue").unwrap();
        assert_eq!(n.text(), "\u{feff}+++\ncolor = \"blue\"\n+++\ntext");
    }

    #[test]
    fn set_refuses_broken_frontmatter() {
        let text = "+++\ntitle = \n+++\nbody";
        let mut n = Note::parse(text);
        assert!(n.set_value("color", "blue").is_err());
        assert_eq!(n.text(), text);
    }

    #[test]
    fn headings() {
        assert_eq!(heading("## Second #\n# First"), Some("Second"));
        assert_eq!(heading("\n  \n# After blanks\ntext"), Some("After blanks"));
        // Only the first line that isn't blank.
        assert_eq!(heading("intro\n# Later"), None);
        assert_eq!(heading("```\n# not\n```"), None);
        assert_eq!(heading("#hashtag\n# x"), None);
        assert_eq!(heading("#\n# x"), None);
        assert_eq!(heading("    # code"), None);
        assert_eq!(heading("   ###### Six ##"), Some("Six"));
        // A frontmatter `title` is just an unknown key.
        let n = Note::parse("+++\ntitle = \"Old\"\n+++\ntext");
        assert!(n.error.is_none() && n.warnings.is_empty());
        assert_eq!(n.title(), None);
    }

    #[test]
    fn pinning_to_an_app_keeps_comments() {
        let ff = w("firefox", "Mozilla Firefox");
        let mut n = Note::parse("+++\n# mine\ntitle = \"T\" # kept\n+++\nbody\n");
        assert!(n.global() && !n.pinned_to(&ff));
        n.pin(&ff, false).unwrap();
        assert_eq!(
            n.text(),
            "+++\n# mine\ntitle = \"T\" # kept\napps = [\"firefox\"]\n+++\nbody\n"
        );
        assert!(n.pinned_to(&ff) && !n.global());
        // Not twice; another app joins.
        n.pin(&ff, false).unwrap();
        n.pin(&w("org.x[1]", ""), false).unwrap();
        assert!(
            n.text().contains("apps = [\"firefox\", \"org.x[[]1[]]\"]"),
            "{}",
            n.text()
        );
        assert!(n.pinned_to(&w("org.x[1]", "")));
        // Unpinning leaves the other app.
        assert!(!n.unpin_leaves_global(&ff));
        n.unpin(&ff).unwrap();
        assert!(!n.pinned_to(&ff) && !n.global());
        n.unpin(&w("org.x[1]", "")).unwrap();
        assert_eq!(n.text(), "+++\n# mine\ntitle = \"T\" # kept\n+++\nbody\n");
        assert!(n.global());
    }

    #[test]
    fn pinning_to_a_window() {
        let foot = w("foot", "~/projects/wl-shell");
        let mut n = Note::parse("+++\napps = [\"firefox\"]\n+++\n");
        n.pin(&foot, true).unwrap();
        assert!(n.pinned_to(&foot));
        assert!(!n.pinned_to(&w("foot", "~/other")));
        assert!(
            n.text()
                .contains("[[match]]\napp = \"foot\"\ntitle = \"~/projects/wl-shell\"\n"),
            "{}",
            n.text()
        );
        // Inline tables stay inline.
        let mut n = Note::parse("+++\nmatch = [{ title = \"*Jira*\" }]\n+++\n");
        n.pin(&foot, true).unwrap();
        assert!(n.pinned_to(&foot) && n.error.is_none(), "{}", n.text());
        assert_eq!(n.meta.matchers.len(), 2);
        // Unpinning removes every matcher that matches, apps and tables.
        let mut n = Note::parse(
            "+++\napps = [\"foot\", \"firefox\"]\n[[match]]\ntitle = \"*wl-shell*\"\n[[match]]\ntitle = \"*jira*\"\n+++\n",
        );
        assert!(!n.unpin_leaves_global(&foot));
        n.unpin(&foot).unwrap();
        assert!(!n.pinned_to(&foot));
        assert_eq!(n.meta.matchers.len(), 2, "{}", n.text());
        let mut n = Note::parse("+++\nmatch = [{ app = \"foot\" }]\n+++\nx");
        assert!(n.unpin_leaves_global(&foot));
        n.unpin(&foot).unwrap();
        assert_eq!(n.text(), "x");
        // Tags keep it from being global.
        let n = Note::parse("+++\napps = [\"foot\"]\ntags = [\"t\"]\n+++\n");
        assert!(!n.unpin_leaves_global(&foot));
        assert!(Note::parse("").pin(&w("", "x"), false).is_err());
    }

    #[test]
    fn due_dates_and_datetimes() {
        use crate::due::{Civil, Fixed};
        let due = |v: &str| Note::parse(format!("+++\ndue = {v}\n+++\n")).due();
        assert_eq!(
            due("2026-11-20"),
            Some(Due::Day(Civil::new(2026, 11, 20, 0, 0)))
        );
        assert_eq!(
            due("2026-11-20T09:00"),
            Some(Due::Local(Civil::new(2026, 11, 20, 9, 0)))
        );
        let at = due("2026-11-20T09:00:00+01:00").unwrap();
        assert_eq!(at.at(&Fixed(0)), Civil::new(2026, 11, 20, 8, 0).as_utc());
        assert!(Note::parse("no frontmatter").due().is_none());
        let n = Note::parse("+++\ndue = 2026-11-20\n+++\n");
        assert!(n.error.is_none() && n.warnings.is_empty());
    }

    #[test]
    fn a_bad_due_is_a_warning() {
        for bad in [
            "\"tomorrow\"",
            "\"2026-11-20\"",
            "09:00",
            "3",
            "[2026-11-20]",
        ] {
            let n = Note::parse(format!("+++\ndue = {bad}\ncolor = \"pink\"\n+++\n"));
            assert!(n.error.is_none(), "{bad}: {:?}", n.error);
            assert_eq!(n.due(), None, "{bad}");
            assert_eq!(n.warnings.len(), 1, "{bad}: {:?}", n.warnings);
            assert!(n.warnings[0].starts_with("due: "), "{:?}", n.warnings);
            assert!(n.troubled());
            // The rest of the frontmatter still counts.
            assert_eq!(n.meta.color, Some(Color::Preset("pink")));
        }
    }

    #[test]
    fn desktop() {
        let n = Note::parse("+++\ndesktop = true\n+++\nx");
        assert!(n.meta.desktop && n.global() && n.warnings.is_empty());
        let n = Note::parse("+++\ndesktop = 'yes'\n+++\nx");
        assert!(!n.meta.desktop && n.warnings.len() == 1);
        let text = "+++\ncolor = 'pink' # paper\n+++\n# T\n";
        let mut n = Note::parse(text);
        n.set_desktop(true).unwrap();
        assert_eq!(
            n.text(),
            "+++\ncolor = 'pink' # paper\ndesktop = true\n+++\n# T\n"
        );
        assert!(n.meta.desktop);
        n.set_desktop(false).unwrap();
        assert_eq!(n.text(), text);
        let mut n = Note::parse("plain\n");
        n.set_desktop(true).unwrap();
        n.set_desktop(false).unwrap();
        assert_eq!(n.text(), "plain\n");
    }

    #[test]
    fn setting_and_clearing_due_keeps_the_rest() {
        let text = "+++\n# mine\ntitle = \"T\" # kept\n+++\nbody\n";
        let mut n = Note::parse(text);
        let dt: toml_edit::Datetime = "2026-11-20T09:00".parse().unwrap();
        n.set_due(Some(dt)).unwrap();
        assert_eq!(
            n.text(),
            "+++\n# mine\ntitle = \"T\" # kept\ndue = 2026-11-20T09:00\n+++\nbody\n"
        );
        assert!(n.due().is_some());
        let day: toml_edit::Datetime = "2026-12-01".parse().unwrap();
        n.set_due(Some(day)).unwrap();
        assert!(n.text().contains("due = 2026-12-01\n"), "{}", n.text());
        n.set_due(None).unwrap();
        assert_eq!(n.text(), text);
        assert!(n.due().is_none());
    }

    #[test]
    fn files_parse_in_order_and_warn_about_non_strings() {
        let note = Note::parse(
            "+++\napps = ['firefox']\nfiles = ['/tmp/report.pdf', 42, '../.files/scan.png', true]\n+++\nbody",
        );
        assert_eq!(
            note.meta.files,
            ["/tmp/report.pdf", "../.files/scan.png"].map(PathBuf::from)
        );
        assert_eq!(note.warnings.len(), 2);
        assert!(note.warnings.iter().all(|w| w.starts_with("files: ")));
        assert!(note.error.is_none() && note.matches(Some(&w("firefox", ""))));

        let note = Note::parse("+++\nfiles = '/tmp/report.pdf'\ncolor = 'pink'\n+++\n");
        assert!(note.error.is_none() && note.meta.files.is_empty());
        assert_eq!(note.warnings.len(), 1);
        assert_eq!(note.meta.color, Some(Color::Preset("pink")));
    }

    #[test]
    fn files_round_trip_without_frontmatter() {
        let text = "\u{feff}# Body\n\n[old link](file:///tmp/old.pdf)\n";
        let mut note = Note::parse(text);
        assert!(note.meta.files.is_empty());
        let files = [PathBuf::from("/tmp/report.pdf")];
        note.add_files(&files).unwrap();
        assert_eq!(
            note.text(),
            "\u{feff}+++\nfiles = [\"/tmp/report.pdf\"]\n+++\n# Body\n\n[old link](file:///tmp/old.pdf)\n"
        );
        assert_eq!(note.meta.files, files);
        note.remove_files(&files).unwrap();
        assert_eq!(note.text(), text);
        assert!(note.meta.files.is_empty());
    }

    #[test]
    fn files_round_trip_beside_other_metadata() {
        let text = "+++  \n# keep\ncolor  = 'pink' # paper\n\n[[match]]\napp = 'foot'\n+++\t";
        let mut note = Note::parse(text);
        let files = ["/tmp/a space.pdf", "../.files/scan.png"].map(PathBuf::from);
        note.add_files(&files).unwrap();
        assert_eq!(
            note.text(),
            "+++  \n# keep\ncolor  = 'pink' # paper\nfiles = [\n  \"/tmp/a space.pdf\",\n  \"../.files/scan.png\",\n]\n\n[[match]]\napp = 'foot'\n+++\t"
        );
        assert_eq!(note.meta.files, files);
        note.remove_files(&files).unwrap();
        assert_eq!(note.text(), text);
    }

    #[test]
    fn files_move_to_the_end_and_keep_comments_in_crlf_notes() {
        let text = "+++\r\napps = ['foot']\r\n\r\n# above\r\n'files'  =  ['/a', '/b']  # stash\r\n# below\r\ncolor = 'pink'\r\n+++\r\n\r\nExact body\r\n";
        let mut note = Note::parse(text);
        note.add_files(&["/a", "/c", "/a"].map(PathBuf::from))
            .unwrap();
        assert_eq!(note.meta.files, ["/b", "/c", "/a"].map(PathBuf::from));
        assert_eq!(
            note.text(),
            text.replace(
                "['/a', '/b']",
                "[\r\n  \"/b\",\r\n  \"/c\",\r\n  \"/a\",\r\n]"
            )
        );
        note.remove_files(&["/b", "/missing", "/c"].map(PathBuf::from))
            .unwrap();
        assert_eq!(note.meta.files, [PathBuf::from("/a")]);
        assert_eq!(note.text(), text.replace("['/a', '/b']", "[\"/a\"]"));
        note.remove_files(&[PathBuf::from("/a")]).unwrap();
        assert_eq!(
            note.text(),
            text.replace("'files'  =  ['/a', '/b']  # stash", "# stash")
        );
    }

    #[test]
    fn files_keep_comments_inside_the_array_when_it_shrinks() {
        let text = "+++\nfiles = [\n  # a path\n  '/a', # another path\n  '/b',\n  # last comment\n]\n+++\n";
        let mut note = Note::parse(text);
        note.remove_files(&[PathBuf::from("/a")]).unwrap();
        assert_eq!(
            note.text(),
            "+++\n  # a path\n # another path\n  # last comment\nfiles = [\"/b\"]\n+++\n"
        );
    }

    #[test]
    fn files_escape_paths_on_a_single_line() {
        let mut note = Note::parse("body");
        let files = [PathBuf::from(
            "../.files/with \"quotes\" \\ and\n+++\nnewlines",
        )];
        note.add_files(&files).unwrap();
        assert_eq!(note.meta.files, files);
        assert_eq!(note.body(), "body");
        assert_eq!(note.frontmatter().unwrap().lines().count(), 1);
    }

    #[test]
    fn files_do_not_overwrite_broken_frontmatter() {
        for text in [
            "+++\napps = [\n+++\nbody",
            "+++\n[files]\npath = '/a'\n+++\nbody",
        ] {
            let mut note = Note::parse(text);
            assert!(note.add_files(&[PathBuf::from("/b")]).is_err());
            assert_eq!(note.text(), text);
        }
    }
}
