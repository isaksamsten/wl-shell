//! A single-line text field's text, caret and selection: wl-note's
//! drawer filter and the dock's plugin inputs (`ui.input`).
//!
//! The usual keys (`Field::key`): characters insert, Backspace and Delete
//! remove (a word with Ctrl), the arrows move (by words with Ctrl, and
//! select with Shift), Home and End go to the ends, Ctrl+A selects all,
//! Ctrl+U clears; Ctrl+C, Ctrl+X and Ctrl+V are the caller's to carry out
//! (they need the clipboard).

use smithay_client_toolkit::seat::keyboard::Keysym;

/// What a key did to a field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldKey {
    /// Not a field's key: it is the caller's.
    Ignored,
    /// The caret or selection moved (or nothing changed).
    Moved,
    /// The text changed.
    Edited,
    /// Copy this (Ctrl+C).
    Copy(String),
    /// This was cut (Ctrl+X): copy it; the text changed.
    Cut(String),
    /// Paste the clipboard (Ctrl+V).
    Paste,
}

/// A single-line input field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub text: String,
    /// A byte index of `text`, on a char boundary.
    pub caret: usize,
    anchor: usize,
}

impl Field {
    /// Edit `text`, the caret at its end.
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_string(),
            caret: text.len(),
            anchor: text.len(),
        }
    }

    /// Put the caret at byte `at` (or the char boundary before it).
    pub fn set_caret(&mut self, at: usize) {
        self.caret = at.min(self.text.len());
        self.snap();
        self.anchor = self.caret;
    }

    /// Replace the text, the caret at its end.
    pub fn set_text(&mut self, text: &str) {
        *self = Self::new(text);
    }

    /// Move the caret to byte `at`, keeping the anchor: a drag selects.
    pub fn drag_to(&mut self, at: usize) {
        self.caret = at.min(self.text.len());
        self.snap();
    }

    fn snap(&mut self) {
        while !self.text.is_char_boundary(self.caret) {
            self.caret -= 1;
        }
    }

    pub fn selection(&self) -> Option<std::ops::Range<usize>> {
        (self.anchor != self.caret)
            .then(|| self.anchor.min(self.caret)..self.anchor.max(self.caret))
    }

    pub fn selected(&self) -> Option<&str> {
        self.selection().map(|r| &self.text[r])
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }

    pub fn cut(&mut self) -> Option<String> {
        let range = self.selection()?;
        let text = self.text[range.clone()].to_owned();
        self.text.replace_range(range.clone(), "");
        self.set_caret(range.start);
        Some(text)
    }

    pub fn extend_from(&mut self, anchor: usize) {
        self.anchor = anchor;
    }

    pub fn anchor(&self) -> usize {
        self.anchor
    }

    /// Type `s` at the caret; line breaks and other control characters
    /// are left out.
    pub fn insert(&mut self, s: &str) {
        let s: String = s.chars().filter(|c| !c.is_control()).collect();
        if s.is_empty() {
            return;
        }
        self.cut();
        self.text.insert_str(self.caret, &s);
        self.caret += s.len();
        self.anchor = self.caret;
    }

    /// Where the char before `at` starts.
    fn prev(&self, at: usize) -> usize {
        self.text[..at]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    /// Where the char at `at` ends.
    fn next(&self, at: usize) -> usize {
        self.text[at..]
            .chars()
            .next()
            .map_or(at, |c| at + c.len_utf8())
    }

    /// The start of the word before the caret.
    fn word_back(&self) -> usize {
        let before = &self.text[..self.caret];
        let trimmed = before.trim_end();
        match trimmed.rfind(char::is_whitespace) {
            Some(i) => i + trimmed[i..].chars().next().map_or(1, char::len_utf8),
            None => 0,
        }
    }

    /// The end of the word after the caret.
    fn word_forward(&self) -> usize {
        let after = &self.text[self.caret..];
        let skipped = after.len() - after.trim_start().len();
        let rest = &after[skipped..];
        let word = rest.find(char::is_whitespace).unwrap_or(rest.len());
        self.caret + skipped + word
    }

    pub fn left(&mut self, word: bool) {
        self.caret = match word {
            true => self.word_back(),
            false => self.prev(self.caret),
        };
        self.anchor = self.caret;
    }

    pub fn right(&mut self, word: bool) {
        self.caret = match word {
            true => self.word_forward(),
            false => self.next(self.caret),
        };
        self.anchor = self.caret;
    }

    pub fn home(&mut self) {
        self.caret = 0;
        self.anchor = self.caret;
    }

    pub fn end(&mut self) {
        self.caret = self.text.len();
        self.anchor = self.caret;
    }

    /// Remove the char (or word) before the caret.
    pub fn backspace(&mut self, word: bool) {
        if self.cut().is_some() {
            return;
        }
        let from = match word {
            true => self.word_back(),
            false => self.prev(self.caret),
        };
        self.text.replace_range(from..self.caret, "");
        self.caret = from;
        self.anchor = self.caret;
    }

    /// Remove the char (or word) after the caret.
    pub fn delete(&mut self, word: bool) {
        if self.cut().is_some() {
            return;
        }
        let to = match word {
            true => self.word_forward(),
            false => self.next(self.caret),
        };
        self.text.replace_range(self.caret..to, "");
    }

    /// Select the word (or the run of spaces) at byte `at`: what a
    /// double click selects.
    pub fn select_word(&mut self, at: usize) {
        self.set_caret(at);
        let at = self.caret;
        let space = |c: char| c.is_whitespace();
        let in_space = (self.text[at..].chars().next())
            .or_else(|| self.text[..at].chars().next_back())
            .is_some_and(space);
        let same = |c: char| space(c) == in_space;
        let start = (self.text[..at].char_indices().rev())
            .take_while(|(_, c)| same(*c))
            .last()
            .map_or(at, |(i, _)| i);
        let end = (self.text[at..].char_indices())
            .find(|(_, c)| !same(*c))
            .map_or(self.text.len(), |(i, _)| at + i);
        self.anchor = start;
        self.caret = end;
    }

    /// Carry out key `sym` (with the text it types, `utf8`). Shift
    /// extends the selection with the moves.
    pub fn key(
        &mut self,
        sym: Keysym,
        ctrl: bool,
        shift: bool,
        alt: bool,
        utf8: Option<&str>,
    ) -> FieldKey {
        let anchor = self.anchor;
        let text = self.text.clone();
        let out = match sym {
            Keysym::c | Keysym::C if ctrl => {
                return match self.selected() {
                    Some(s) => FieldKey::Copy(s.to_owned()),
                    None => FieldKey::Moved,
                };
            }
            Keysym::x | Keysym::X if ctrl => {
                return match self.cut() {
                    Some(s) => FieldKey::Cut(s),
                    None => FieldKey::Moved,
                };
            }
            Keysym::v | Keysym::V if ctrl => return FieldKey::Paste,
            Keysym::a | Keysym::A if ctrl => {
                self.select_all();
                return FieldKey::Moved;
            }
            Keysym::u | Keysym::U if ctrl => {
                self.select_all();
                self.cut();
                FieldKey::Edited
            }
            Keysym::BackSpace => {
                self.backspace(ctrl);
                FieldKey::Edited
            }
            Keysym::Delete | Keysym::KP_Delete => {
                self.delete(ctrl);
                FieldKey::Edited
            }
            Keysym::Left | Keysym::KP_Left => {
                match self.selection() {
                    // Without Shift, a selection collapses to its start.
                    Some(r) if !shift && !ctrl => self.set_caret(r.start),
                    _ => self.left(ctrl),
                }
                FieldKey::Moved
            }
            Keysym::Right | Keysym::KP_Right => {
                match self.selection() {
                    Some(r) if !shift && !ctrl => self.set_caret(r.end),
                    _ => self.right(ctrl),
                }
                FieldKey::Moved
            }
            Keysym::Home | Keysym::KP_Home => {
                self.home();
                FieldKey::Moved
            }
            Keysym::End | Keysym::KP_End => {
                self.end();
                FieldKey::Moved
            }
            _ if !ctrl && !alt => match utf8.filter(|s| s.chars().any(|c| !c.is_control())) {
                Some(s) => {
                    self.insert(s);
                    FieldKey::Edited
                }
                None => FieldKey::Ignored,
            },
            _ => FieldKey::Ignored,
        };
        match out {
            FieldKey::Moved if shift => {
                self.extend_from(anchor);
                FieldKey::Moved
            }
            FieldKey::Edited if self.text == text => FieldKey::Moved,
            out => out,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_and_moving() {
        let mut t = Field::new("Groceries");
        assert_eq!(t.caret, 9);
        t.insert(" list\n");
        assert_eq!(t.text, "Groceries list");
        t.home();
        t.insert("My ");
        assert_eq!((t.text.as_str(), t.caret), ("My Groceries list", 3));
        t.right(false);
        t.left(false);
        t.left(false);
        assert_eq!(t.caret, 2);
        t.end();
        t.left(true);
        assert_eq!(t.caret, 13);
        t.left(true);
        assert_eq!(t.caret, 3);
        t.right(true);
        assert_eq!(t.caret, 12);
        t.right(true);
        assert_eq!(t.caret, 17);
        t.right(false);
        assert_eq!(t.caret, 17);
    }

    #[test]
    fn removing() {
        let mut t = Field::new("one two  three");
        t.backspace(false);
        assert_eq!(t.text, "one two  thre");
        t.backspace(true);
        assert_eq!(t.text, "one two  ");
        t.backspace(true);
        assert_eq!(t.text, "one ");
        t.home();
        t.delete(true);
        assert_eq!(t.text, " ");
        t.delete(false);
        t.delete(false);
        t.backspace(false);
        assert_eq!((t.text.as_str(), t.caret), ("", 0));
    }

    #[test]
    fn multibyte_chars() {
        let mut t = Field::new("Grüße 日本");
        t.left(false);
        assert_eq!(&t.text[t.caret..], "本");
        t.backspace(false);
        assert_eq!(t.text, "Grüße 本");
        t.backspace(false);
        assert_eq!(t.text, "Grüße本");
        t.set_caret(3);
        assert_eq!(t.caret, 2);
        t.delete(false);
        assert_eq!(t.text, "Grße本");
    }

    #[test]
    fn keys() {
        let mut t = Field::new("one two");
        let k = |t: &mut Field, sym, ctrl, shift, utf8| t.key(sym, ctrl, shift, false, utf8);
        assert_eq!(
            k(&mut t, Keysym::x, false, false, Some("x")),
            FieldKey::Edited
        );
        assert_eq!(t.text, "one twox");
        // Shift selects with the moves; Ctrl moves by words.
        assert_eq!(k(&mut t, Keysym::Left, true, true, None), FieldKey::Moved);
        assert_eq!(t.selected(), Some("twox"));
        assert_eq!(
            k(&mut t, Keysym::c, true, false, None),
            FieldKey::Copy("twox".into())
        );
        // Left collapses a selection to its start.
        k(&mut t, Keysym::Left, false, false, None);
        assert_eq!((t.caret, t.selection()), (4, None));
        k(&mut t, Keysym::End, false, true, None);
        assert_eq!(
            k(&mut t, Keysym::x, true, false, None),
            FieldKey::Cut("twox".into())
        );
        assert_eq!(t.text, "one ");
        assert_eq!(k(&mut t, Keysym::v, true, false, None), FieldKey::Paste);
        // Nothing to delete: not an edit.
        t.home();
        assert_eq!(
            k(&mut t, Keysym::BackSpace, false, false, None),
            FieldKey::Moved
        );
        assert_eq!(
            k(&mut t, Keysym::Return, false, false, Some("\r")),
            FieldKey::Ignored
        );
        assert_eq!(
            k(&mut t, Keysym::Escape, false, false, None),
            FieldKey::Ignored
        );
        assert_eq!(k(&mut t, Keysym::u, true, false, None), FieldKey::Edited);
        assert_eq!(t.text, "");
    }

    #[test]
    fn words_and_drags() {
        let mut t = Field::new("say  hello");
        t.select_word(7);
        assert_eq!(t.selected(), Some("hello"));
        t.select_word(4);
        assert_eq!(t.selected(), Some("  "));
        t.select_word(10);
        assert_eq!(t.selected(), Some("hello"));
        t.set_caret(1);
        t.drag_to(5);
        assert_eq!(t.selected(), Some("ay  "));
        t.set_text("new");
        assert_eq!((t.caret, t.selection()), (3, None));
    }
}
