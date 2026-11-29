//! Removing and restoring stash entries, and deciding when an owned file
//! can be moved to the Trash.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pulldown_cmark::{Event, Parser, Tag};
use wl_shell_notes::{Index, Note};

use crate::{files, markdown};

pub const UNDO_TIME: Duration = Duration::from_secs(5);

/// Paths as written in the frontmatter, and their order before removal.
pub struct Removal {
    before: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
}

impl Removal {
    /// `selected` contains paths relative to the process, not to the note.
    /// None is an explicit Select All, including paths that aren't mounted.
    pub fn take(note: &mut Note, dir: &Path, selected: Option<&[PathBuf]>) -> Result<Self, String> {
        let before = note.meta.files.clone();
        let removed: Vec<_> = before
            .iter()
            .filter(|p| selected.is_none_or(|paths| paths.contains(&dir.join(p))))
            .cloned()
            .collect();
        note.remove_files(&removed)?;
        Ok(Self { before, removed })
    }

    /// Restore relative to the old neighbors, leaving intervening drops
    /// and edits in place. A file re-added in the meantime stays put.
    pub fn restore(&self, note: &mut Note) -> Result<(), String> {
        let mut files = note.meta.files.clone();
        for (i, path) in self.before.iter().enumerate().rev() {
            if !self.removed.contains(path) || files.contains(path) {
                continue;
            }
            let position = |p: &PathBuf| files.iter().position(|f| f == p);
            let at = self.before[i + 1..]
                .iter()
                .find_map(position)
                .or_else(|| {
                    self.before[..i]
                        .iter()
                        .rev()
                        .find_map(position)
                        .map(|j| j + 1)
                })
                .unwrap_or(0);
            files.insert(at, path.clone());
        }
        if files != note.meta.files {
            note.set_files(&files)?;
        }
        Ok(())
    }
}

/// Only regular files inside the real `.files` directory are ours. In
/// particular, neither a symlink in the stash nor a symlinked `.files`
/// directory gives us permission to trash its target.
pub fn owned_path(notes: &Path, path: &Path) -> Option<PathBuf> {
    let dir = notes.canonicalize().ok()?.join(files::IMAGES_DIR);
    if !dir.symlink_metadata().ok()?.is_dir() || !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let path = path.canonicalize().ok()?;
    path.starts_with(&dir).then_some(path)
}

/// Remove referenced paths from the candidates. This includes inline and
/// reference-style links and images, whether or not we render them as images.
pub fn keep_body_refs(body: &str, dir: &Path, candidates: &mut HashSet<PathBuf>) {
    for event in Parser::new(body) {
        if candidates.is_empty() {
            break;
        }
        let Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) = event else {
            continue;
        };
        // Try the literal path (as for images) as well as the path of a
        // link with a fragment or query. Don't split encoded delimiters.
        let dest = dest_url.as_ref();
        keep_ref(markdown::image_path(dest, dir), candidates);
        let link = dest.split(['#', '?']).next().unwrap_or(dest);
        if link != dest {
            keep_ref(markdown::image_path(link, dir), candidates);
        }
        // Opening a text link also accepts paths relative to $HOME.
        if let Some(rest) = link.strip_prefix("~/")
            && let Some(home) = std::env::var_os("HOME")
        {
            keep_ref(markdown::image_path(rest, Path::new(&home)), candidates);
        }
    }
}

fn keep_ref(path: Option<PathBuf>, candidates: &mut HashSet<PathBuf>) {
    if let Some(path) = path.and_then(|p| p.canonicalize().ok()) {
        candidates.remove(&path);
    }
}

/// Scan from disk just before trashing; a watcher event for a new reference
/// may still be waiting to be dispatched. If we can't read the notes, keep
/// the files. Hidden notes (in the app's state) are in the index too.
pub fn keep_index_refs(dir: &Path, candidates: &mut HashSet<PathBuf>) -> Result<(), String> {
    let (index, errors) = Index::load(dir);
    if !errors.is_empty() {
        return Err(errors.join("; "));
    }
    for (rel, entry) in index.iter() {
        if candidates.is_empty() {
            break;
        }
        let note = &entry.note;
        if let Some(error) = &note.error {
            return Err(format!("{}: {error}", dir.join(rel).display()));
        }
        let note_dir = dir.join(rel.parent().unwrap_or(Path::new("")));
        for path in &note.meta.files {
            keep_ref(Some(note_dir.join(path)), candidates);
        }
        keep_body_refs(note.body(), &note_dir, candidates);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("wl-note-stash-{}-{name}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn write(&self, rel: &str, content: &str) -> PathBuf {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path.canonicalize().unwrap()
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn undo_restores_order_without_overwriting_later_changes() {
        let mut note = Note::parse("+++\n# keep\nfiles = ['a', 'b', 'c', 'd']\n+++\nBody\n");
        let selected = ["/notes/b", "/notes/d"].map(PathBuf::from);
        let removal = Removal::take(&mut note, Path::new("/notes"), Some(&selected)).unwrap();
        assert_eq!(note.meta.files, ["a", "c"].map(PathBuf::from));
        note.add_files(&["e".into()]).unwrap();
        removal.restore(&mut note).unwrap();
        assert_eq!(
            note.meta.files,
            ["a", "b", "c", "d", "e"].map(PathBuf::from)
        );
        assert!(note.text().contains("# keep"));
        assert_eq!(note.body(), "Body\n");

        let all = Removal::take(&mut note, Path::new("/notes"), None).unwrap();
        assert!(!note.text().contains("files ="));
        note.add_files(&["f".into()]).unwrap();
        all.restore(&mut note).unwrap();
        assert_eq!(
            note.meta.files,
            ["a", "b", "c", "d", "e", "f"].map(PathBuf::from)
        );
        assert_eq!(note.body(), "Body\n");
    }

    #[test]
    fn scans_stashes_and_markdown_in_other_notes() {
        let t = Temp::new("refs");
        let stashed = t.write(".files/stashed.png", "");
        let linked = t.write(".files/link space.png", "");
        let image = t.write(".files/image.png", "");
        let uri = t.write(".files/uri.png", "");
        let orphan = t.write(".files/orphan.png", "");
        t.write("original.md", "# The file was removed here\n");
        t.write(
            "work/stash.md",
            "+++\nfiles = ['../.files/stashed.png']\n+++\n",
        );
        t.write(
            "work/deep/links.md",
            &format!(
                "[link](../../.files/link%20space.png#part) and [uri](<file://{}>)\n\n\
                 > Inline ![image][scan]\n\n[scan]: ../../.files/image.png\n\n\
                 `[not a link](../../.files/orphan.png)`\n",
                uri.display()
            ),
        );
        let mut candidates = HashSet::from([stashed, linked, image, uri, orphan.clone()]);
        keep_index_refs(&t.0, &mut candidates).unwrap();
        assert_eq!(candidates, HashSet::from([orphan]));
    }

    #[test]
    fn ownership_does_not_follow_symlinks_out_of_the_store() {
        use std::os::unix::fs::symlink;
        let t = Temp::new("owned");
        let owned = t.write("notes/.files/shot.png", "");
        let other = t.write("other.png", "");
        fs::create_dir(t.0.join("notes/work")).unwrap();
        let root = t.0.join("notes");
        assert_eq!(
            owned_path(&root, &root.join("work/../.files/shot.png")),
            Some(owned)
        );
        assert_eq!(owned_path(&root, &other), None);
        let link = root.join(".files/link.png");
        symlink(&other, &link).unwrap();
        assert_eq!(owned_path(&root, &link), None);
        symlink(&t.0, root.join(".files/escape")).unwrap();
        assert_eq!(
            owned_path(&root, &root.join(".files/escape/other.png")),
            None
        );
        fs::rename(root.join(".files"), root.join("moved")).unwrap();
        symlink(root.join("moved"), root.join(".files")).unwrap();
        assert_eq!(owned_path(&root, &root.join(".files/shot.png")), None);
    }
}
