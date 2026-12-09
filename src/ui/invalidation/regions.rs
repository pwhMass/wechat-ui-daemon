// SPDX-License-Identifier: MIT
//! Classify existing references once per locator refresh, without per-event allocations or IPC.
use super::Invalidation;
use std::{collections::HashMap, sync::Mutex};

#[derive(Default)]
pub(super) struct Regions {
    editor: Mutex<Option<(String, String)>>,
    sources: Mutex<HashMap<String, HashMap<String, &'static str>>>,
}
impl Invalidation {
    pub(in crate::ui) fn clear_bindings(&self) {
        *self
            .regions
            .editor
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.regions
            .sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
    pub(in crate::ui) fn bind_editor(&self, sender: &str, path: &str) {
        *self
            .regions
            .editor
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((sender.into(), path.into()));
    }
    pub(in crate::ui) fn is_editor(&self, sender: &str, path: &str) -> bool {
        self.regions
            .editor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|(s, p)| s == sender && p == path)
    }
    pub(in crate::ui) fn bind_regions(&self, regions: Vec<((String, String), &'static str)>) {
        let mut sources: HashMap<String, HashMap<String, &'static str>> = HashMap::new();
        for ((sender, path), area) in regions {
            sources.entry(sender).or_default().insert(path, area);
        }
        *self
            .regions
            .sources
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = sources;
    }
    pub(in crate::ui) fn event_region(&self, sender: &str, path: &str) -> &'static str {
        if self.is_editor(sender, path) {
            return "editor";
        }
        self.regions
            .sources
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(sender)
            .and_then(|paths| paths.get(path))
            .copied()
            .unwrap_or("unknown")
    }
}
