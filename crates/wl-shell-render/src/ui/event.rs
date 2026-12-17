//! What happened to a node of a tree on screen, for its plugin: the
//! hosts' tree views produce these, and wl-shell-lua calls the node's
//! handlers with them.

use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub enum PopupEvent {
    Click,
    Toggle(bool),
    Change(f64),
    Commit(f64),
    Link(Arc<str>),
    Swipe(Swipe),
    /// The wheel over a node with `on_scroll`, one per notch.
    Scroll(Swipe),
    /// An input's text changed (its `on_change`).
    Text(Arc<str>),
    /// Enter on an input (its `on_submit`), with its text.
    Submit(Arc<str>),
    /// A flip turned (its `on_flip`): true to its back.
    Flip(bool),
    /// A drag out of the node ended (its `drag.on_done`): `"copy"`,
    /// `"move"`, or None if it was cancelled.
    DragDone(Option<&'static str>),
    /// A sideways snapping scroll area is going to another page (its
    /// `on_page`): which, from 1.
    Page(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Swipe {
    Left,
    Right,
    Up,
    Down,
}

impl Swipe {
    pub fn from_delta(dx: f32, dy: f32) -> Self {
        if dx.abs() >= dy.abs() {
            if dx < 0.0 { Self::Left } else { Self::Right }
        } else if dy < 0.0 {
            Self::Up
        } else {
            Self::Down
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Up => "up",
            Self::Down => "down",
        }
    }
}
