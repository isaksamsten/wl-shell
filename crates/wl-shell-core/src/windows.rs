//! Where windows are: the `window-event-stream`, a line stream
//! (stream.rs) printing one line per output whenever anything about its
//! windows changes. Parsing and state are pure and unit tested.
//!
//! ```text
//! eDP-1 10,10,1714,1064,42 600,40,400,300
//! HDMI-A-1
//! ```
//!
//! A line is the output's connector name, then each window shown on it as
//! `x,y,w,h` in logical pixels relative to the output's top-left corner,
//! with an optional fifth field: the window's ext-foreign-toplevel
//! identifier. Rects aren't clipped to the output. A line replaces all
//! that was known about its output; one with only the name says it has
//! no windows. A malformed line is ignored as a whole. Which windows
//! count (the active workspace's, not minimized, at least partly on the
//! output) is up to the script; topmost first, if it knows.

use std::collections::HashMap;

use crate::shell::{Program, Shell};
use crate::stream::{Hooks, LineStream};

/// A rect in output-local logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
}

/// A window on an output.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub rect: Rect,
    /// The window's ext-foreign-toplevel identifier, if the line gave it.
    pub id: Option<String>,
}

/// One line: its output and that output's windows; None if it is blank
/// or malformed.
pub fn parse_line(line: &str) -> Option<(&str, Vec<Placed>)> {
    let mut words = line.split_whitespace();
    let output = words.next()?;
    let placed = words.map(parse_placed).collect::<Option<Vec<_>>>()?;
    Some((output, placed))
}

/// `x,y,w,h[,id]`; None unless all four numbers are finite, the size
/// isn't negative and the ID (if any) isn't empty.
fn parse_placed(s: &str) -> Option<Placed> {
    let mut fields = s.split(',');
    let mut num = || fields.next()?.parse::<f64>().ok().filter(|v| v.is_finite());
    let (x, y, w, h) = (num()?, num()?, num()?, num()?);
    if w < 0.0 || h < 0.0 {
        return None;
    }
    let id = match fields.next() {
        None => None,
        Some("") => return None,
        Some(id) => Some(id.to_string()),
    };
    if fields.next().is_some() {
        return None;
    }
    Some(Placed {
        rect: Rect::new(x, y, w, h),
        id,
    })
}

/// What the stream said last, per output.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Windows {
    /// Connector -> its windows.
    outputs: HashMap<String, Vec<Placed>>,
}

impl Windows {
    /// Replace `output`'s windows; whether anything changed.
    pub fn report(&mut self, output: &str, placed: Vec<Placed>) -> bool {
        if self.outputs.get(output) == Some(&placed) {
            return false;
        }
        self.outputs.insert(output.to_string(), placed);
        true
    }

    /// `output`'s windows; None while the stream hasn't named it.
    pub fn on(&self, output: &str) -> Option<&[Placed]> {
        self.outputs.get(output).map(Vec::as_slice)
    }

    /// Where window `id` is: its output and rect.
    pub fn find(&self, id: &str) -> Option<(&str, Rect)> {
        self.outputs.iter().find_map(|(output, placed)| {
            let p = placed.iter().find(|p| p.id.as_deref() == Some(id))?;
            Some((output.as_str(), p.rect))
        })
    }

    /// Whether nothing is known.
    pub fn is_empty(&self) -> bool {
        self.outputs.is_empty()
    }

    pub fn clear(&mut self) {
        self.outputs.clear();
    }
}

/// Whether any of `rects` overlaps `area` (touching edges and empty rects
/// don't).
pub fn overlaps(area: Rect, rects: impl IntoIterator<Item = Rect>) -> bool {
    // The spans' intersection along an axis isn't empty.
    let meet = |a0: f64, a1: f64, b0: f64, b1: f64| a0.max(b0) < a1.min(b1);
    rects.into_iter().any(|r| {
        meet(r.x, r.x + r.w, area.x, area.x + area.w)
            && meet(r.y, r.y + r.h, area.y, area.y + area.h)
    })
}

// ---------------------------------------------------------------------------
// the stream

/// The stream, not running until configured.
pub(crate) fn stream<P: Program>() -> LineStream<P> {
    LineStream::new(
        "window-event-stream",
        Hooks {
            locate: locate::<P>,
            line: line::<P>,
            changed: changed::<P>,
        },
    )
}

fn locate<P: Program>(shell: &mut Shell<P>) -> &mut LineStream<P> {
    &mut shell.core.window_stream
}

fn line<P: Program>(shell: &mut Shell<P>, line: &str) {
    let Some((output, placed)) = parse_line(line) else {
        return;
    };
    if shell.core.windows.report(output, placed) {
        let output = output.to_string();
        (shell.program).windows_changed(&mut shell.core, Some(&output));
    }
}

/// The stream exited: nothing is known until it says so again. (A
/// restart says nothing until lines arrive.)
fn changed<P: Program>(shell: &mut Shell<P>) {
    if !shell.core.window_stream.running() {
        shell.core.windows.clear();
        shell.program.windows_changed(&mut shell.core, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f64, y: f64, w: f64, h: f64) -> Placed {
        Placed {
            rect: Rect::new(x, y, w, h),
            id: None,
        }
    }

    fn with_id(p: Placed, id: &str) -> Placed {
        Placed {
            id: Some(id.into()),
            ..p
        }
    }

    #[test]
    fn lines() {
        let (o, p) = parse_line("eDP-1 10,10,1714,1064 -5,0.5,20,30\n").unwrap();
        assert_eq!(o, "eDP-1");
        assert_eq!(
            p,
            [at(10.0, 10.0, 1714.0, 1064.0), at(-5.0, 0.5, 20.0, 30.0)]
        );
        // No windows.
        assert_eq!(parse_line("  DP-2 "), Some(("DP-2", vec![])));
        assert_eq!(parse_line(""), None);
        assert_eq!(parse_line("  \t"), None);
        // A bad rect spoils the line, rather than emptying the output.
        for bad in [
            "eDP-1 1,2,3",
            "eDP-1 1,2,x,4",
            "eDP-1 1,2,-3,4",
            "eDP-1 1,2,inf,4",
            "eDP-1 1,2,NaN,4",
            "eDP-1 1,2,3,4 junk",
            "eDP-1 1,2,3,4,",
            "eDP-1 1,2,3,4,id,6",
            "eDP-1 1,2,3,4,5,6",
        ] {
            assert_eq!(parse_line(bad), None, "{bad}");
        }
    }

    #[test]
    fn ids() {
        let (_, p) = parse_line("eDP-1 0,0,10,10,42").unwrap();
        assert_eq!(p, [with_id(at(0.0, 0.0, 10.0, 10.0), "42")]);
        // Missing, and mixed on one line.
        let (_, p) = parse_line("eDP-1 0,0,10,10 5,5,1,1,abc-1").unwrap();
        assert_eq!(
            p,
            [
                at(0.0, 0.0, 10.0, 10.0),
                with_id(at(5.0, 5.0, 1.0, 1.0), "abc-1")
            ]
        );
    }

    #[test]
    fn reports_say_what_changed() {
        let mut w = Windows::default();
        assert_eq!(w.on("eDP-1"), None);
        assert!(w.report("eDP-1", vec![at(0.0, 0.0, 1.0, 1.0)]));
        assert!(!w.report("eDP-1", vec![at(0.0, 0.0, 1.0, 1.0)]));
        assert_eq!(w.on("eDP-1"), Some(&[at(0.0, 0.0, 1.0, 1.0)][..]));
        // Emptied is known, and differs from unknown.
        assert!(w.report("eDP-1", vec![]));
        assert_eq!(w.on("eDP-1"), Some(&[][..]));
        assert!(!w.report("eDP-1", vec![]));
        assert!(w.report("DP-2", vec![]));
        w.clear();
        assert!(w.is_empty());
        assert_eq!(w.on("DP-2"), None);
    }

    #[test]
    fn finding_windows() {
        let mut w = Windows::default();
        w.report(
            "eDP-1",
            vec![at(0.0, 0.0, 5.0, 5.0), with_id(at(1.0, 2.0, 3.0, 4.0), "a")],
        );
        w.report("DP-2", vec![with_id(at(-10.0, 0.0, 30.0, 40.0), "b")]);
        assert_eq!(w.find("a"), Some(("eDP-1", Rect::new(1.0, 2.0, 3.0, 4.0))));
        assert_eq!(
            w.find("b"),
            Some(("DP-2", Rect::new(-10.0, 0.0, 30.0, 40.0)))
        );
        assert_eq!(w.find("c"), None);
        // Moved to another output.
        w.report("eDP-1", vec![]);
        w.report("DP-2", vec![with_id(at(0.0, 0.0, 1.0, 1.0), "a")]);
        assert_eq!(w.find("a"), Some(("DP-2", Rect::new(0.0, 0.0, 1.0, 1.0))));
    }

    #[test]
    fn overlapping() {
        let area = Rect::new(100.0, 900.0, 400.0, 80.0);
        let r = Rect::new;
        assert!(!overlaps(area, []));
        assert!(overlaps(area, [r(0.0, 0.0, 1920.0, 1080.0)]));
        assert!(overlaps(area, [r(490.0, 970.0, 50.0, 50.0)]));
        // Partly off the output still counts.
        assert!(overlaps(area, [r(-300.0, 500.0, 500.0, 700.0)]));
        // Above it, beside it, and only touching.
        assert!(!overlaps(area, [r(0.0, 0.0, 1920.0, 890.0)]));
        assert!(!overlaps(area, [r(600.0, 900.0, 100.0, 80.0)]));
        assert!(!overlaps(area, [r(0.0, 0.0, 1920.0, 900.0)]));
        assert!(!overlaps(area, [r(500.0, 900.0, 10.0, 10.0)]));
        // Empty rects cover nothing.
        assert!(!overlaps(area, [r(200.0, 950.0, 0.0, 0.0)]));
    }
}
