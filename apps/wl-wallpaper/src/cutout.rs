//! A widget behind what is near in the wallpaper (depth.rs): the depth
//! chosen for it on each wallpaper, and the cutout of the wallpaper on a
//! subsurface right above it.
//!
//! The depth is chosen once per wallpaper and place (`choose`), so the
//! widget never jumps between front and back as its text changes. What is
//! cut follows from what the output shows (`cut`): during a crossfade,
//! of both wallpapers as mixed then, on one buffer per step; at rest, one
//! buffer, made again only when the wallpaper, the box or the depth
//! changes. A widget that moves as the fade starts leaves its old cutout
//! at its old place, so only the new one is blended in. One whose map
//! came late fades in the same way.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::Region;
use wayland_client::QueueHandle;
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface};
use wl_shell_core::globals::Globals;
use wl_shell_core::{Program, Shell};
use wl_shell_log::warn;
use wl_shell_render::Image;
use wl_shell_ui::Sub;
use wl_shell_ui::cache::shm_buffer_part;

use crate::depth::{self, Cover, DepthMap, Front, Px, Split};
use crate::desktop::{Anchor, Rect};
use crate::loader::MapKey;
use crate::surface::{Content, OutputSurface, Shown, ease_in_out};

/// The depth map of a wallpaper shown somewhere.
pub enum MapState {
    Loading,
    /// Not in the cache (yet).
    Missing,
    Ready(Arc<DepthMap>),
}

pub type Maps = HashMap<MapKey, MapState>;

pub fn ready<'a>(maps: &'a Maps, key: &MapKey) -> Option<&'a Arc<DepthMap>> {
    match maps.get(key)? {
        MapState::Ready(map) => Some(map),
        _ => None,
    }
}

/// The depth map a wallpaper would have.
pub fn map_key(content: &Content) -> Option<MapKey> {
    match content {
        Content::Image(key) => MapKey::of(key),
        Content::Color(_) => None,
    }
}

/// Where the config puts a widget: its anchor and margin.
pub type Place = (Anchor, [u32; 4]);

/// The depth chosen for a widget on a wallpaper.
struct Choice {
    of: MapKey,
    place: Place,
    /// Its box then.
    rect: Rect,
    /// None: in front.
    split: Option<Split>,
    /// Chosen when the wallpaper was shown already: fades in from then.
    since: Option<Instant>,
}

/// What a buffer was made of: the wallpapers' serials and weights, and
/// the masks' (with their depths).
#[derive(Clone, Debug, Default, PartialEq)]
struct Made {
    walls: Vec<(u64, f64)>,
    masks: Vec<(u64, Split, f64)>,
}

/// A mask to cut with: the wallpaper it is of, the depth, and how much
/// it counts.
struct Part<'a> {
    of: &'a Shown,
    map: &'a DepthMap,
    split: Split,
    weight: f64,
}

struct View {
    sub: Sub,
    /// The root it is on.
    parent: WlSurface,
    buffer: Option<WlBuffer>,
    made: Made,
    cover: Option<Cover>,
    /// While it blends: each wallpaper's pixels there, and masks, by its
    /// serial.
    walls: Vec<(u64, Px, Vec<u8>)>,
    masks: Vec<(u64, Split, Px, Vec<u8>)>,
}

/// What `cut` did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Step {
    /// The root is to be committed.
    pub changed: bool,
    /// It fades in: another step is due with the next frame.
    pub moving: bool,
}

#[derive(Default)]
pub struct Behind {
    choices: Vec<Choice>,
    /// Where the widget was last presented.
    placed: Option<(Place, Rect)>,
    view: Option<View>,
    /// Replaced buffers, destroyed once the root is committed.
    stale: Vec<WlBuffer>,
}

impl Behind {
    /// In front everywhere; its cutout goes with the next `cut`.
    pub fn forget(&mut self) {
        self.choices.clear();
    }

    /// Whether `cut` has anything to do.
    pub fn active(&self) -> bool {
        self.view.is_some() || !self.choices.is_empty()
    }

    /// The depth it has at `place` on the wallpaper `of`, unless it is in
    /// front.
    pub fn split(&self, of: &MapKey, place: Place) -> Option<Split> {
        self.choice(of, place)?.split
    }

    fn choice(&self, of: &MapKey, place: Place) -> Option<&Choice> {
        (self.choices.iter()).find(|c| c.of == *of && c.place == place)
    }

    /// Whether a depth is to be chosen for its box at `rect`.
    pub fn undecided(&self, of: &MapKey, place: Place, rect: Rect) -> bool {
        self.choice(of, place)
            .is_none_or(|c| !depth::same_box(c.rect, rect))
    }

    /// `found` is its depth there; with `late`, the wallpaper is shown
    /// already, so its cutout fades in (if it had no depth there yet).
    pub fn choose(
        &mut self,
        of: MapKey,
        place: Place,
        rect: Rect,
        found: Result<Split, Front>,
        late: bool,
    ) {
        let first = !self.choices.iter().any(|c| c.of == of);
        self.choices.retain(|c| c.of != of || c.place != place);
        self.choices.push(Choice {
            of,
            place,
            rect,
            split: found.ok(),
            since: (late && first).then(Instant::now),
        });
    }

    /// It is presented at `place`, in `rect`, from the next commit on:
    /// the depths of other places go, and of wallpapers not `live`.
    pub fn settle(&mut self, place: Place, rect: Rect, live: &[MapKey]) {
        self.placed = Some((place, rect));
        self.choices
            .retain(|c| c.place == place && live.contains(&c.of));
    }

    /// Its depth while it has a cutout, for the stacking.
    pub fn depth(&self) -> Option<f64> {
        let (_, split, _) = self.view.as_ref()?.made.masks.last()?;
        Some(split.threshold)
    }

    /// Its cutout from the wallpaper `shown` alone (for pictures): the
    /// depth, and what of the buffer.
    pub fn picture(&self, shown: &Shown, logical: (u32, u32)) -> Option<(Split, Px)> {
        let (place, rect) = self.placed?;
        let split = self.split(&map_key(&shown.content)?, place)?;
        Some((split, depth::cover(rect, logical, shown.made_for)?.px))
    }

    /// Bring its cutout on `root` up to date with what `surface` shows
    /// from the next commit of the root on; without `root`, it has none.
    pub fn cut<P: Program>(
        &mut self,
        g: &Globals,
        root: Option<&WlSurface>,
        surface: &OutputSurface,
        maps: &Maps,
        fade: Duration,
        qh: &QueueHandle<Shell<P>>,
    ) -> Step {
        let mut moving = false;
        let mut parts: Vec<Part> = Vec::new();
        let target = root.zip(self.placed).zip(surface.size);
        let (shown, incoming) = surface.showing();
        let f = incoming.map_or(0.0, |(_, f)| f);
        let walls: Vec<(&Shown, f64)> = [shown.map(|s| (s, 1.0 - f)), incoming]
            .into_iter()
            .flatten()
            .collect();
        if let Some(((_, (place, _)), _)) = target {
            for &(shown, share) in &walls {
                let Some(key) = map_key(&shown.content) else {
                    continue;
                };
                let Some(c) = self.choice(&key, place) else {
                    continue;
                };
                let (Some(split), Some(map)) = (c.split, ready(maps, &key)) else {
                    continue;
                };
                let late = c.since.map_or(1.0, |t| progress(t.elapsed(), fade));
                moving |= late < 1.0;
                parts.push(Part {
                    of: shown,
                    map,
                    split,
                    weight: share * ease_in_out(late),
                });
            }
        }
        let cover = target
            .zip(parts.last())
            .and_then(|(((_, (_, rect)), size), p)| depth::cover(rect, size, p.of.made_for));
        let (Some(root), Some(cover)) = (root, cover) else {
            let changed = self.drop_view();
            return Step {
                changed,
                moving: false,
            };
        };
        let made = Made {
            walls: walls.iter().map(|(s, w)| (s.buffer.serial, *w)).collect(),
            masks: (parts.iter())
                .map(|p| (p.of.buffer.serial, p.split, p.weight))
                .collect(),
        };
        if self.view.as_ref().is_some_and(|v| v.parent != *root) {
            self.drop_view();
        }
        if let Some(v) = &self.view
            && v.made == made
            && v.cover == Some(cover)
        {
            return Step {
                changed: false,
                moving,
            };
        }
        if self.view.is_none() {
            // Copied by the surface, so it goes at the end.
            let no_input = match Region::new(&g.compositor) {
                Ok(region) => region,
                Err(e) => {
                    warn!("cutout: {e}");
                    return Step::default();
                }
            };
            self.view = Some(View {
                sub: Sub::new(g, root, &no_input, qh),
                parent: root.clone(),
                buffer: None,
                made: Made::default(),
                cover: None,
                walls: Vec::new(),
                masks: Vec::new(),
            });
        }
        let view = self.view.as_mut().expect("made");
        let data = view.compose(&walls, &parts, cover.px);
        let part = Image {
            width: cover.px.w,
            height: cover.px.h,
            data,
        };
        match shm_buffer_part(g, cover.size, &part, cover.offset, qh) {
            Ok(buffer) => {
                view.sub.show(&buffer);
                view.sub.place(cover.at);
                view.sub.commit();
                self.stale.extend(view.buffer.replace(buffer));
            }
            Err(e) => warn!("cutout: {e}"),
        }
        view.made = made;
        view.cover = Some(cover);
        Step {
            changed: true,
            moving,
        }
    }

    fn drop_view(&mut self) -> bool {
        let Some(view) = self.view.take() else {
            return false;
        };
        self.stale.extend(view.buffer);
        true
    }

    /// Stack its cutout, if it is on `root`, right above `sibling` (the
    /// widget's topmost surface); what the next one goes above. A widget
    /// that just went on another root has it on the old one till `cut`.
    pub fn stack_above(&self, root: &WlSurface, sibling: &WlSurface) -> Option<WlSurface> {
        let sub = &self.view.as_ref().filter(|v| v.parent == *root)?.sub;
        sub.place_above(sibling);
        Some(sub.surface().clone())
    }

    /// The root was committed: replaced buffers go.
    pub fn flush(&mut self) {
        for buffer in self.stale.drain(..) {
            buffer.destroy();
        }
    }
}

impl Drop for Behind {
    fn drop(&mut self) {
        // The subsurface before its buffer.
        self.drop_view();
        self.flush();
    }
}

impl View {
    /// The cutout of `px`: `walls` mixed, by the masks of `parts`.
    fn compose(&mut self, walls: &[(&Shown, f64)], parts: &[Part], px: Px) -> Vec<u8> {
        if let ([(wall, _)], [part]) = (walls, parts)
            && part.weight == 1.0
            && let Some(p) = &wall.buffer.pixels
        {
            self.walls.clear();
            self.masks.clear();
            return p.with_data(|pixels| depth::layer(pixels, part.map, part.split, px));
        }
        let is_wall = |k: &(u64, Px, Vec<u8>), s: &Shown| k.0 == s.buffer.serial && k.1 == px;
        let is_mask = |k: &(u64, Split, Px, Vec<u8>), p: &Part| {
            k.0 == p.of.buffer.serial && k.1 == p.split && k.2 == px
        };
        (self.walls).retain(|k| walls.iter().any(|(s, _)| is_wall(k, s)));
        (self.masks).retain(|k| parts.iter().any(|p| is_mask(k, p)));
        for (s, _) in walls {
            if !self.walls.iter().any(|k| is_wall(k, s)) {
                (self.walls).push((s.buffer.serial, px, part_of(s, px)));
            }
        }
        for p in parts {
            if !self.masks.iter().any(|k| is_mask(k, p)) {
                let mask = depth::mask(p.map, p.split, px);
                (self.masks).push((p.of.buffer.serial, p.split, px, mask));
            }
        }
        let walls: Vec<(&[u8], f64)> = (walls.iter())
            .filter_map(|(s, w)| {
                let k = self.walls.iter().find(|k| is_wall(k, s))?;
                Some((&k.2[..], *w))
            })
            .collect();
        let masks: Vec<(&[u8], f64)> = (parts.iter())
            .filter_map(|p| {
                let k = self.masks.iter().find(|k| is_mask(k, p))?;
                Some((&k.3[..], p.weight))
            })
            .collect();
        depth::blend(&walls, &masks, px.w as usize * px.h as usize)
    }
}

/// The part `px` of the wallpaper `shown`, or its color.
fn part_of(shown: &Shown, px: Px) -> Vec<u8> {
    let size = shown.made_for;
    if let Some(p) = &shown.buffer.pixels
        && (p.width, p.height) == size
        && px.x + px.w <= size.0
        && px.y + px.h <= size.1
    {
        return p.with_data(|pixels| depth::crop(pixels, size, px));
    }
    let color = match &shown.content {
        Content::Color(c) => *c,
        Content::Image(key) => key.color,
    };
    let [r, g, b, _] = color.to_be_bytes();
    [b, g, r, 255].repeat(px.w as usize * px.h as usize)
}

/// How far a fade of `length` is after `elapsed`.
fn progress(elapsed: Duration, length: Duration) -> f64 {
    match length.is_zero() {
        true => 1.0,
        false => (elapsed.as_secs_f64() / length.as_secs_f64()).min(1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Fit;

    fn key(path: &str) -> MapKey {
        MapKey {
            path: path.into(),
            mtime: None,
            size: (10, 10),
            fit: Fit::Cover,
        }
    }

    const SPLIT: Split = Split {
        threshold: 0.4,
        gap: 0.3,
    };

    #[test]
    fn chosen_once_per_wallpaper_and_place() {
        let mut b = Behind::default();
        let (low, high) = ((Anchor::Bottom, [48; 4]), (Anchor::Top, [48; 4]));
        let rect = Rect::new(100.0, 100.0, 300.0, 100.0);
        let (dark, light) = (key("dark"), key("light"));
        assert!(b.undecided(&dark, low, rect));
        b.choose(dark.clone(), low, rect, Ok(SPLIT), false);
        assert_eq!(b.split(&dark, low), Some(SPLIT));
        // Another digit: as it was. Another size, place or wallpaper: anew.
        assert!(!b.undecided(&dark, low, Rect { w: 290.0, ..rect }));
        assert!(b.undecided(&dark, low, Rect { w: 200.0, ..rect }));
        assert!(b.undecided(&dark, high, rect) && b.undecided(&light, low, rect));
        // In front is a choice too.
        b.choose(light.clone(), high, rect, Err(Front::Even), false);
        assert!(!b.undecided(&light, high, rect));
        assert_eq!(b.split(&light, high), None);
        // Until it is presented at its new place, it keeps the old one's.
        assert_eq!(b.split(&dark, low), Some(SPLIT));
        b.settle(high, rect, &[dark.clone(), light.clone()]);
        assert_eq!(b.split(&dark, low), None);
        assert!(!b.undecided(&light, high, rect));
        b.settle(high, rect, &[dark]);
        assert!(!b.active());
    }

    #[test]
    fn only_the_first_late_choice_fades_in() {
        let mut b = Behind::default();
        let place = (Anchor::Top, [0; 4]);
        let rect = Rect::new(0.0, 0.0, 100.0, 100.0);
        b.choose(key("a"), place, rect, Ok(SPLIT), true);
        assert!(b.choices[0].since.is_some());
        b.choose(key("a"), place, rect, Ok(SPLIT), true);
        assert!(b.choices.len() == 1 && b.choices[0].since.is_none());
        let ms = Duration::from_millis;
        assert_eq!(progress(ms(100), ms(400)), 0.25);
        assert_eq!(
            (progress(ms(900), ms(400)), progress(ms(0), ms(0))),
            (1.0, 1.0)
        );
    }
}
