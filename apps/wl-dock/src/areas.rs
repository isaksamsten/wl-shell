//! Areas: surfaces plugins open out of the dock (`shell.area.open{…}`),
//! as the dock queues them. Pure; unit tested.
//!
//! One area shows at a time. Prompts go first: high ones before the
//! others, then the oldest first; the others wait in the queue (the area
//! shows `1 of 3`), their attentions on. Without a prompt, the newest
//! panel shows. A panel opened while a prompt shows goes behind it; a
//! prompt that comes while a panel shows replaces it (`replaced`). An
//! area opened again with its key is updated in place, keeping its tree
//! until a new one comes. One without a tree yet doesn't show.

use std::sync::Arc;

use wl_shell_lua::ui::Node;
use wl_shell_lua::{Area, AreaKind};

/// An area's identity: its plugin instance and key.
pub type AreaId = (String, String);

/// An area as the queue keeps it.
#[derive(Clone, Debug)]
pub struct Held {
    pub instance: String,
    pub area: Area,
    pub tree: Option<Arc<Node>>,
}

impl Held {
    pub fn id(&self) -> AreaId {
        (self.instance.clone(), self.area.key.clone())
    }

    pub fn prompt(&self) -> bool {
        self.area.kind == AreaKind::Prompt
    }
}

/// The areas plugins opened.
#[derive(Debug, Default)]
pub struct Queue {
    held: Vec<Held>,
}

impl Queue {
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    fn find(&self, instance: &str, key: &str) -> Option<usize> {
        (self.held.iter()).position(|h| h.instance == instance && h.area.key == key)
    }

    /// Open `area` of `instance` (or update it). The areas it replaces: a
    /// prompt replaces the panel that shows.
    pub fn open(&mut self, instance: &str, area: Area) -> Vec<AreaId> {
        let mut gone = Vec::new();
        let showing = self.current().filter(|h| !h.prompt()).map(Held::id);
        if area.kind == AreaKind::Prompt
            && let Some(panel) = showing
            && panel != (instance.to_string(), area.key.clone())
        {
            self.held.retain(|h| h.id() != panel);
            gone.push(panel);
        }
        match self.find(instance, &area.key) {
            Some(i) => self.held[i].area = area,
            None => self.held.push(Held {
                instance: instance.to_string(),
                area,
                tree: None,
            }),
        }
        gone
    }

    /// Its tree came (or went).
    pub fn set_tree(&mut self, instance: &str, key: &str, tree: Option<Arc<Node>>) {
        if let Some(i) = self.find(instance, key) {
            self.held[i].tree = tree;
        }
    }

    /// Close it; false if there is no such area.
    pub fn close(&mut self, instance: &str, key: &str) -> bool {
        let Some(i) = self.find(instance, key) else {
            return false;
        };
        self.held.remove(i);
        true
    }

    /// Whether every area has its tree.
    #[cfg(test)]
    pub fn all_drawn(&self) -> bool {
        self.held.iter().all(|h| h.tree.is_some())
    }

    /// The prompts, in the order they show (with trees or not).
    fn prompts(&self) -> Vec<&Held> {
        let mut prompts: Vec<&Held> = self.held.iter().filter(|h| h.prompt()).collect();
        prompts.sort_by_key(|h| (!h.area.high, h.area.serial));
        prompts
    }

    /// The area that shows, if any has a tree.
    pub fn current(&self) -> Option<&Held> {
        let prompt = self.prompts().into_iter().find(|h| h.tree.is_some());
        prompt.or_else(|| {
            (self.held.iter())
                .filter(|h| !h.prompt() && h.tree.is_some())
                .max_by_key(|h| h.area.serial)
        })
    }

    /// Where the current prompt is in the queue, and how many there are
    /// (`1 of 3`); None if a panel shows, or no more than one prompt.
    pub fn position(&self) -> Option<(usize, usize)> {
        let current = self.current().filter(|h| h.prompt())?.id();
        let prompts = self.prompts();
        let i = prompts.iter().position(|h| h.id() == current)?;
        (prompts.len() > 1).then_some((i + 1, prompts.len()))
    }

    /// The areas that wait (all but the current one).
    pub fn waiting(&self) -> impl Iterator<Item = &Held> {
        let current = self.current().map(Held::id);
        (self.held.iter()).filter(move |h| Some(h.id()) != current)
    }

    /// The keys of `instance`'s areas, for asking their trees again.
    pub fn keys_of(&self, instance: &str) -> Vec<String> {
        (self.held.iter())
            .filter(|h| h.instance == instance)
            .map(|h| h.area.key.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(key: &str, kind: AreaKind, high: bool, serial: u64) -> Area {
        Area {
            key: key.into(),
            kind,
            high,
            attention: None,
            serial,
        }
    }

    fn current(q: &Queue) -> Option<String> {
        q.current().map(|h| h.area.key.clone())
    }

    fn tree() -> Option<Arc<Node>> {
        Some(Arc::new(Node::text("x")))
    }

    #[test]
    fn prompts_queue_before_panels() {
        let mut q = Queue::default();
        assert!(
            q.open("p", area("history", AreaKind::Panel, false, 1))
                .is_empty()
        );
        // Without a tree, it doesn't show.
        assert_eq!(current(&q), None);
        q.set_tree("p", "history", tree());
        assert_eq!(current(&q), Some("history".into()));
        // A prompt replaces the panel that shows.
        let gone = q.open("a", area("perm-1", AreaKind::Prompt, false, 2));
        assert_eq!(gone, [("p".to_string(), "history".to_string())]);
        q.set_tree("a", "perm-1", tree());
        // A panel opened now goes behind it.
        q.open("p", area("history", AreaKind::Panel, false, 3));
        q.set_tree("p", "history", tree());
        assert_eq!(current(&q), Some("perm-1".into()));
        // A high prompt goes first; then the oldest.
        q.open("a", area("perm-2", AreaKind::Prompt, false, 4));
        q.open("a", area("perm-3", AreaKind::Prompt, true, 5));
        q.set_tree("a", "perm-2", tree());
        q.set_tree("a", "perm-3", tree());
        assert_eq!(current(&q), Some("perm-3".into()));
        assert_eq!(q.position(), Some((1, 3)));
        assert_eq!(q.waiting().count(), 3);
        q.close("a", "perm-3");
        assert_eq!(current(&q), Some("perm-1".into()));
        assert_eq!(q.position(), Some((1, 2)));
        q.close("a", "perm-1");
        assert_eq!(q.position(), None);
        q.close("a", "perm-2");
        assert_eq!(current(&q), Some("history".into()));
        assert_eq!(q.position(), None);
        // Opened again: updated in place, its tree kept.
        assert!(
            q.open("p", area("history", AreaKind::Panel, false, 9))
                .is_empty()
        );
        assert_eq!(current(&q), Some("history".into()));
        assert!(q.close("p", "history"));
        assert!(q.is_empty());
    }
}
