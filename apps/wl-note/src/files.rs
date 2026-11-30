//! What drops and pastes bring: files for the stash, images saved with
//! the notes, or text (including web links).
//!
//! Only a file list, a link, images and text are ever read. A drag's
//! other types stay unread: GTK sources list `DELETE`, and a read of it
//! is how a move's target tells the source to delete the original.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use wl_shell_notes::Note;
use wl_shell_render::files::uri_list;

pub const URI_LIST: &str = "text/uri-list";

/// A link and its title, as Firefox drags one (and maybe other browsers):
/// UTF-16, the URL, a newline, the title.
const LINK: &str = "text/x-moz-url";

/// Titles longer than this many characters are cut at a word.
const MAX_TITLE: usize = 80;

/// The text types, best first: Thunderbird's bare `text/plain` escapes
/// what isn't ASCII (`\C3\A4` for `ä`), so UTF-8 comes first.
pub const TEXT: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

/// The image types taken, best first, with their files' extensions. PNG
/// first, as it loses nothing of what the source decoded.
const IMAGES: [(&str, &str); 4] = [
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
];

/// Where dropped and pasted images are kept, in the notes directory: a
/// dot directory, so the index leaves it out, but synced with the notes.
pub const IMAGES_DIR: &str = ".files";

fn is_image(mime: &str) -> bool {
    IMAGES.iter().any(|(m, _)| m.eq_ignore_ascii_case(mime))
}

fn is(mime: &str, of: &str) -> bool {
    mime.eq_ignore_ascii_case(of)
}

/// The types to read of those `mimes` offers, best first.
///
/// With a file list or a link: those, then the images, then one text
/// type. A browser offers an image on a page with the link around it;
/// the image itself is what was dragged, the link its source. Without
/// either: the text, then the images, so a text selection from a source
/// that may also offer a picture of it stays text.
pub fn readable(mimes: &[String]) -> Vec<String> {
    let find = |mime: &str| mimes.iter().find(|m| is(m, mime)).cloned();
    let links: Vec<_> = find(URI_LIST).into_iter().chain(find(LINK)).collect();
    let images = IMAGES.iter().filter_map(|(m, _)| find(m));
    let text = preferred_text(mimes);
    match links.is_empty() {
        false => links.into_iter().chain(images).chain(text).collect(),
        true => text.into_iter().chain(images).collect(),
    }
}

/// The preferred plain text type, if the offer has one.
pub fn preferred_text(mimes: &[String]) -> Option<String> {
    TEXT.into_iter()
        .find_map(|mime| mimes.iter().find(|m| is(m, mime)).cloned())
}

pub fn is_text(mime: &str) -> bool {
    TEXT.iter().any(|t| is(mime, t))
}

/// What one read of a drop's or paste's types gave.
#[derive(Debug, PartialEq)]
pub enum Read {
    /// Take this.
    Take(Dropped),
    /// An image, to save with this extension (`keep_image`).
    Image(&'static str),
    /// Nothing usable: read the next type.
    Next,
}

impl Read {
    /// Keep an image as a file only. The caller takes the waiting link
    /// only if no usable payload (including a saved image) comes.
    pub fn keep(self, notes: &Path, data: &[u8]) -> Result<Option<Dropped>, String> {
        match self {
            Self::Take(dropped) => Ok(Some(dropped)),
            Self::Image(ext) => {
                keep_image(notes, ext, data).map(|path| Some(Dropped::Files(vec![path])))
            }
            Self::Next => Ok(None),
        }
    }
}

/// What `data` of type `mime` gives, `rest` being the types still to
/// read.
///
/// A web link (from the list, or with its title) waits in `fallback`
/// while an image or a link with a title may still come. A later link
/// replaces it, and a plain text type (the same URL, from a browser)
/// takes it instead. Once nothing else comes, take `fallback`.
pub fn read(mime: &str, data: &[u8], rest: &[String], fallback: &mut Option<Dropped>) -> Read {
    if is_image(mime) {
        return match image_ext(mime, data) {
            Some(ext) => Read::Image(ext),
            None => Read::Next,
        };
    }
    if is_text(mime)
        && let Some(link) = fallback.take()
    {
        return Read::Take(link);
    }
    let parsed = match is(mime, LINK) {
        true => titled_link(data).map(Dropped::Text),
        false => Dropped::parse(mime, data),
    };
    let more = rest.iter().any(|m| is_image(m) || is(m, LINK));
    match parsed {
        Some(link @ Dropped::Text(_)) if (is(mime, URI_LIST) || is(mime, LINK)) && more => {
            *fallback = Some(link);
            Read::Next
        }
        Some(dropped) => Read::Take(dropped),
        None => Read::Next,
    }
}

/// A `text/x-moz-url` as Markdown: `[title](<url>)`, or `<url>` if it
/// has no title. One web link only.
fn titled_link(data: &[u8]) -> Option<String> {
    let utf16 = data.len().is_multiple_of(2) && data.iter().skip(1).step_by(2).any(|b| *b == 0);
    let text = match utf16 {
        true => {
            let units: Vec<u16> = (data.as_chunks::<2>().0.iter())
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            String::from_utf16(&units).ok()?
        }
        false => String::from_utf8(data.to_vec()).ok()?,
    };
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.split('\n').map(|l| l.trim_matches(['\r', '\0']));
    let url = lines.next()?.trim();
    let title = lines.next().unwrap_or_default();
    // More links than one: not one link (the text type has them).
    if lines.any(|l| !l.trim().is_empty()) {
        return None;
    }
    let auto = crate::row::paste_text(url).filter(|s| s.starts_with('<'))?;
    let title = short_title(title);
    if title.is_empty() || title == url || url.contains('\\') {
        return Some(auto);
    }
    let title = label(&escape_references(&title));
    Some(format!("[{title}](<{}>)", escape_references(url)))
}

/// `title` on one line, its spaces collapsed, cut at a word if long.
fn short_title(title: &str) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.chars().count() <= MAX_TITLE {
        return title;
    }
    let cut: String = title.chars().take(MAX_TITLE).collect();
    let cut = match cut.rfind(' ') {
        Some(i) if i > MAX_TITLE / 2 => &cut[..i],
        _ => &cut,
    };
    format!(
        "{}…",
        cut.trim_end_matches([' ', ',', ';', ':', '-', '|', '·'])
    )
}

/// `text` for a link's text or destination, where CommonMark decodes
/// `&name;` and `&#123;`: such an `&` is written `&amp;`.
fn escape_references(url: &str) -> String {
    let mut out = String::new();
    for (i, c) in url.char_indices() {
        let reference = || {
            let rest = &url[i + 1..];
            rest.find(';').is_some_and(|end| {
                end > 0
                    && rest[..end]
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '#')
            })
        };
        match c {
            '&' if reference() => out.push_str("&amp;"),
            c => out.push(c),
        }
    }
    out
}

/// The extension for an image of type `mime`, if `data` starts as such
/// an image does (sources offer types they then send nothing for).
fn image_ext(mime: &str, data: &[u8]) -> Option<&'static str> {
    let (_, ext) = IMAGES.iter().find(|(m, _)| m.eq_ignore_ascii_case(mime))?;
    let ok = match *ext {
        "png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" => data.starts_with(&[0xff, 0xd8, 0xff]),
        "webp" => data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WEBP",
        "gif" => data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a"),
        _ => false,
    };
    ok.then_some(ext)
}

/// Write an image into `dir` (made if missing) as `stem.ext`, or
/// `stem-2.ext` and so on if taken. Never replaces a file.
pub fn save_image(dir: &Path, stem: &str, ext: &str, data: &[u8]) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    for n in 1..1000 {
        let name = match n {
            1 => format!("{stem}.{ext}"),
            n => format!("{stem}-{n}.{ext}"),
        };
        let path = dir.join(name);
        let mut file = match std::fs::File::create_new(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        if let Err(e) = file.write_all(data).and_then(|()| file.sync_all()) {
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        return Ok(path);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("{stem}.{ext}: every name is taken"),
    ))
}

/// Keep an image that came as data in the notes directory, named after
/// the time, and return its path.
pub fn keep_image(notes: &Path, ext: &str, data: &[u8]) -> Result<PathBuf, String> {
    let dir = std::path::absolute(notes.join(IMAGES_DIR))
        .map_err(|e| format!("{}: {e}", notes.display()))?;
    save_image(&dir, &crate::create::now_stem(), ext, data)
        .map_err(|e| format!("{}: {e}", dir.display()))
}

/// What a drop or paste brings.
#[derive(Clone, Debug, PartialEq)]
pub enum Dropped {
    /// Local files, for the stash.
    Files(Vec<PathBuf>),
    /// Text (a lone URL already as `<url>`, a titled one as a link).
    Text(String),
}

impl Dropped {
    /// What `data` of type `mime` brings; None if nothing usable, so the
    /// next type can be tried. A uri-list of local files gives files, of
    /// one URL gives it as text; anything else is text.
    pub fn parse(mime: &str, data: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(data).ok()?;
        if !mime.eq_ignore_ascii_case(URI_LIST) {
            return crate::row::paste_text(text).map(Dropped::Text);
        }
        if let Some(paths) = wl_shell_render::files::parse_uri_list(text) {
            return Some(Dropped::Files(paths));
        }
        let mut urls = (text.lines())
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('#'));
        let first = urls.next()?;
        match urls.next() {
            None => crate::row::paste_text(first).map(Dropped::Text),
            Some(_) => None,
        }
    }

    /// A new note's body and files. Unlike a text drop, a plain text
    /// paste into a new note keeps its original whitespace.
    pub fn into_note_parts(self, paste: bool) -> (Option<String>, Vec<PathBuf>) {
        match self {
            Self::Files(paths) => (None, paths),
            Self::Text(text) if paste => (Some(text), Vec::new()),
            Self::Text(text) => (Some(append_text("", &text, "\n")), Vec::new()),
        }
    }
}

/// What starts a new block after `body`: ending its last line, then a
/// blank line.
fn block_start(body: &str, newline: &str) -> String {
    let mut out = String::new();
    if !body.is_empty() && !body.ends_with('\n') {
        out.push_str(newline);
    }
    if !body.trim().is_empty()
        && body
            .lines()
            .last()
            .is_some_and(|line| !line.trim().is_empty())
    {
        out.push_str(newline);
    }
    out
}

/// The lines of dropped text, without the blank space around it or at
/// their ends (a non-breaking space too, which apps add).
pub fn text_lines(text: &str) -> impl Iterator<Item = &str> {
    text.trim().lines().map(str::trim_end)
}

/// `text` as a block of its own after `body`, in `newline`s.
pub fn append_text(body: &str, text: &str, newline: &str) -> String {
    let mut out = block_start(body, newline);
    for line in text_lines(text) {
        out.push_str(line);
        out.push_str(newline);
    }
    out
}

/// Append a text drop to a closed note or a filled template.
pub fn append_to_note(note: &Note, added: &str) -> String {
    let mut text = note.text().to_owned();
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if note.body().is_empty() && !text.is_empty() && !text.ends_with('\n') {
        text.push_str(newline);
    }
    text.push_str(&append_text(note.body(), added, newline));
    text
}

/// Make stash entries relative when both the note and the file are
/// under `notes`. Scratch notes live elsewhere and can later be kept
/// as regular notes, so their imported paths stay absolute.
pub fn stash_paths(notes: &Path, note_dir: &Path, paths: &[PathBuf]) -> Vec<PathBuf> {
    let absolute = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let notes = absolute(notes);
    let note_dir = absolute(note_dir);
    let from = note_dir.strip_prefix(&notes).ok();
    paths
        .iter()
        .map(|path| {
            let path = absolute(path);
            // A file dragged out of a subfolder's stash can contain `..`.
            let resolved = path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
                .then(|| path.canonicalize().ok())
                .flatten();
            let clean = resolved.as_deref().unwrap_or(&path);
            match (from, clean.strip_prefix(&notes)) {
                (Some(from), Ok(to)) => {
                    let common = from
                        .components()
                        .zip(to.components())
                        .take_while(|(a, b)| a == b)
                        .count();
                    let up = from.components().count() - common;
                    let mut local: PathBuf = std::iter::repeat_n("..", up).collect();
                    local.extend(to.components().skip(common));
                    if local.as_os_str().is_empty() {
                        PathBuf::from(".")
                    } else {
                        local
                    }
                }
                _ => path,
            }
        })
        .collect()
}

/// Reuse an existing spelling of the same path on a re-drop, so an
/// absolute entry and its relative equivalent don't become duplicates.
pub fn add_to_stash(
    note: &mut Note,
    notes: &Path,
    dir: &Path,
    paths: &[PathBuf],
) -> Result<(), String> {
    let mut paths = stash_paths(notes, dir, paths);
    let existing: Vec<_> = note.meta.files.iter().map(|path| dir.join(path)).collect();
    let comparable = stash_paths(notes, dir, &existing);
    for path in &mut paths {
        if let Some(i) = comparable.iter().position(|p| p == path) {
            *path = note.meta.files[i].clone();
        }
    }
    note.add_files(&paths)
}

/// Recognize this process's in-memory drag without reading its URI list.
/// The standard offers are still available to other apps.
pub fn local_drag_mime() -> String {
    format!("application/x-wl-note-drag-{}", std::process::id())
}

pub fn offer(paths: &[PathBuf]) -> Vec<(String, Vec<u8>)> {
    let plain = paths
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n");
    vec![
        (URI_LIST.into(), uri_list(paths).into_bytes()),
        ("text/plain".into(), plain.into_bytes()),
        (local_drag_mime(), Vec::new()),
    ]
}

/// `title` as a link's text, escaping only what would make Markdown of
/// it, so the note stays readable as it is.
pub fn label(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if matches!(c, '\\' | '[' | ']' | '*' | '_' | '`' | '<' | '>' | '~') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use wl_shell_render::files::parse_uri_list;

    #[test]
    fn local_drop_round_trip() {
        let paths = vec![PathBuf::from("/tmp/a b.pdf"), PathBuf::from("/tmp/c#d.pdf")];
        let payload = offer(&paths);
        assert_eq!(payload[0].0, URI_LIST);
        let data = std::str::from_utf8(&payload[0].1).unwrap();
        assert_eq!(data, "file:///tmp/a%20b.pdf\r\nfile:///tmp/c%23d.pdf\r\n");
        assert_eq!(parse_uri_list(data), Some(paths.clone()));
        assert!(parse_uri_list(&format!("{data}file://elsewhere/tmp/a\r\n")).is_none());
        assert_eq!(
            payload[1],
            ("text/plain".into(), b"/tmp/a b.pdf\n/tmp/c#d.pdf".to_vec())
        );
        let mimes: Vec<_> = payload.into_iter().map(|(mime, _)| mime).collect();
        assert!(mimes.contains(&local_drag_mime()));
        assert_eq!(readable(&mimes), [URI_LIST, "text/plain"]);
    }

    fn strings(m: &[&str]) -> Vec<String> {
        m.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn images_come_before_a_list_s_url_and_after_plain_text() {
        // Firefox dragging an image (from the probe), DELETE and all.
        let firefox = strings(&[
            "text/x-moz-url",
            "_NETSCAPE_URL",
            "text/html",
            "text/plain",
            "text/plain; charset=utf-8",
            "UTF8_STRING",
            "application/x-moz-nativeimage",
            "image/png",
            "image/jpeg",
            "image/jpg",
            "image/gif",
            "application/x-moz-file-promise",
            "text/uri-list",
            "text/plain;charset=utf-8",
            "DELETE",
        ]);
        assert_eq!(
            readable(&firefox),
            [
                "text/uri-list",
                "text/x-moz-url",
                "image/png",
                "image/jpeg",
                "image/gif",
                "text/plain;charset=utf-8"
            ]
        );
        // No list: a selection offering a picture of itself stays text.
        let office = strings(&["image/png", "text/plain;charset=utf-8"]);
        assert_eq!(readable(&office), ["text/plain;charset=utf-8", "image/png"]);
        assert_eq!(readable(&strings(&["image/jpeg"])), ["image/jpeg"]);
        // A link dragged in Firefox: no list, but a titled link first.
        let link = strings(&[
            "text/x-moz-url",
            "_NETSCAPE_URL",
            "text/plain;charset=utf-8",
        ]);
        assert_eq!(
            readable(&link),
            ["text/x-moz-url", "text/plain;charset=utf-8"]
        );
    }

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn titled_links_from_the_browser() {
        // Probed: a link in a search result.
        let fast =
            utf16("https://fast.com/\nFast.com: Internet Speed Test Fast.com https://fast.com");
        assert_eq!(
            titled_link(&fast).as_deref(),
            Some("[Fast.com: Internet Speed Test Fast.com https://fast.com](<https://fast.com/>)")
        );
        // Probed: an image result's link, its title the text around it.
        let long = utf16(
            "https://oxfordlearning.com/common-types-of-test-takers/\nCommon Types of Test \
             Takers (& Study Tips For Each) | Oxford LearningCommon Types of Test Takers (& \
             Study Tips For Each) | Oxford Learning1,500 × 1,0001,500 × 1,000",
        );
        let link = titled_link(&long).unwrap();
        let (title, url) = link.split_once("](").unwrap();
        assert!(
            title.starts_with("[Common Types of Test Takers (& Study Tips"),
            "{link}"
        );
        assert!(
            title.ends_with('…') && title.chars().count() <= MAX_TITLE + 2,
            "{link}"
        );
        assert_eq!(
            url,
            "<https://oxfordlearning.com/common-types-of-test-takers/>)"
        );
        // Markdown in a title, and references, stay as they read.
        let marked = utf16("https://a.se/?q=1&amp;x\n[*Big*] &copy; deal\n");
        assert_eq!(
            titled_link(&marked).as_deref(),
            Some(r"[\[\*Big\*\] &amp;copy; deal](<https://a.se/?q=1&amp;amp;x>)")
        );
        // No title, or the URL as it: `<url>`. UTF-8 is read too.
        assert_eq!(
            titled_link(b"https://a.se/\n").as_deref(),
            Some("<https://a.se/>")
        );
        let same = utf16("https://a.se/\nhttps://a.se/");
        assert_eq!(titled_link(&same).as_deref(), Some("<https://a.se/>"));
        // Not a web link, or more than one.
        assert_eq!(titled_link(&utf16("file:///tmp/a\na")), None);
        assert_eq!(
            titled_link(&utf16("https://a.se/\na\nhttps://b.se/\nb")),
            None
        );
    }

    #[test]
    fn an_image_discards_the_link_it_came_from() {
        const PNG: &[u8] = b"\x89PNG\r\n\x1a\n rest";
        let rest = strings(&["text/x-moz-url", "image/png", "text/plain"]);
        let mut fallback = None;
        let list = read(URI_LIST, b"https://a.se/page\r\n", &rest, &mut fallback);
        assert_eq!(list, Read::Next);
        // The titled link replaces the bare one.
        let titled = utf16("https://a.se/page\nThe page");
        assert_eq!(read(LINK, &titled, &rest[1..], &mut fallback), Read::Next);
        let source = Dropped::Text("[The page](<https://a.se/page>)".into());
        assert_eq!(fallback, Some(source.clone()));
        let image = read("image/png", PNG, &rest[2..], &mut fallback);
        assert_eq!(image, Read::Image("png"));
        let dir = std::env::temp_dir().join(format!("wl-note-image-drop-{}", std::process::id()));
        let dropped = image.keep(&dir, PNG).unwrap().or(fallback.take()).unwrap();
        let Dropped::Files(paths) = dropped else {
            panic!("expected only the image")
        };
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].parent(), Some(dir.join(IMAGES_DIR).as_path()));
        assert_eq!(std::fs::read(&paths[0]).unwrap(), PNG);
        std::fs::remove_dir_all(dir).unwrap();
        // No image after all: the text type (the same URL) takes the link.
        let mut waiting = Some(source.clone());
        let plain = read("text/plain", b"https://a.se/page", &[], &mut waiting);
        assert_eq!(plain, Read::Take(source.clone()));
        assert_eq!(read(LINK, &titled, &[], &mut waiting), Read::Take(source));
    }

    #[test]
    fn a_list_s_web_url_waits_for_the_image() {
        const PNG: &[u8] = b"\x89PNG\r\n\x1a\n rest";
        let url = b"https://example.com/cat\r\n";
        let link = Dropped::Text("<https://example.com/cat>".into());
        let mut fallback = None;
        let rest = strings(&["image/png", "text/plain"]);
        assert_eq!(read(URI_LIST, url, &rest, &mut fallback), Read::Next);
        assert_eq!(fallback, Some(link.clone()));
        assert_eq!(
            read("image/png", PNG, &rest[1..], &mut fallback),
            Read::Image("png")
        );
        // A type offered and sent empty, or not what it says: the next.
        assert_eq!(read("image/png", b"", &[], &mut fallback), Read::Next);
        assert_eq!(read("image/jpeg", PNG, &[], &mut fallback), Read::Next);
        // No image to come: the link is taken at once.
        let mut none = None;
        let text = strings(&["text/plain"]);
        assert_eq!(read(URI_LIST, url, &text, &mut none), Read::Take(link));
        assert_eq!(none, None);
        // Local files are always taken.
        let files = read(URI_LIST, b"file:///tmp/a.png\r\n", &rest, &mut none);
        assert_eq!(files, Read::Take(Dropped::Files(vec!["/tmp/a.png".into()])));
    }

    #[test]
    fn kept_images_never_replace_a_file() {
        let dir = std::env::temp_dir().join(format!("wl-note-images-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = save_image(&dir, "2026-11-20-1041", "png", b"one").unwrap();
        let b = save_image(&dir, "2026-11-20-1041", "png", b"two").unwrap();
        assert_eq!(a.file_name().unwrap(), "2026-11-20-1041.png");
        assert_eq!(b.file_name().unwrap(), "2026-11-20-1041-2.png");
        assert_eq!(std::fs::read(&a).unwrap(), b"one");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_files_first_then_utf8_text() {
        let mimes = |m: &[&str]| m.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Thunderbird dragging text: its UTF-8 type, not the escaped one.
        let offered = mimes(&["text/html", "text/plain", "text/plain;charset=utf-8"]);
        assert_eq!(readable(&offered), ["text/plain;charset=utf-8"]);
        let offered = mimes(&["DELETE", "text/plain", "text/uri-list"]);
        assert_eq!(readable(&offered), ["text/uri-list", "text/plain"]);
        assert!(readable(&mimes(&["DELETE", "application/x-moz-internal-item-list"])).is_empty());
    }

    #[test]
    fn parses_what_a_drop_brings() {
        let files = Dropped::parse(URI_LIST, b"file:///tmp/a%20b.eml\r\n");
        assert_eq!(files, Some(Dropped::Files(vec!["/tmp/a b.eml".into()])));
        let url = Dropped::parse(URI_LIST, b"https://example.com/x\r\n");
        assert_eq!(url, Some(Dropped::Text("<https://example.com/x>".into())));
        // Several URLs that aren't files: the text type is tried next.
        assert_eq!(
            Dropped::parse(URI_LIST, b"https://a.se\r\nhttps://b.se\r\n"),
            None
        );
        let text = Dropped::parse("text/plain;charset=utf-8", " fråga Anna\n".as_bytes());
        assert_eq!(text, Some(Dropped::Text(" fråga Anna\n".into())));
        assert_eq!(Dropped::parse("text/plain", b" \n"), None);
        assert_eq!(Dropped::parse("text/plain", b"\xff\xfe"), None);
    }

    #[test]
    fn dropped_text_is_its_own_block_or_goes_in_place() {
        // The non-breaking space Thunderbird puts first goes with the trim.
        let text = "\u{a0}pratade om SP1?\u{a0}\r\nVad tycker ni?\n";
        let expected = "pratade om SP1?\nVad tycker ni?\n";
        assert_eq!(append_text("", text, "\n"), expected);
        assert_eq!(append_text("a", text, "\n"), format!("\n\n{expected}"));
        assert_eq!(append_text("a\n", text, "\n"), format!("\n{expected}"));
        assert_eq!(append_text("a\n\n", text, "\n"), expected);
        // After a file list, a paragraph of its own, not an item.
        let after = append_text("- [a](file:///tmp/a)\n", text, "\r\n");
        assert_eq!(after, "\r\npratade om SP1?\r\nVad tycker ni?\r\n");
        // In an editor: right at the offset, as typed.
        assert_eq!(
            text_lines(text).collect::<Vec<_>>().join("\n"),
            expected.trim_end()
        );
    }
}
