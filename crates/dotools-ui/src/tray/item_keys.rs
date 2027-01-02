use super::{HostShellHandles, HotKey, key_name, parse_key};
use crate::messages as msg;
use dotools_core::service::ItemHotkey;
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

/// Generation numbers prevent a queued event from executing a later assignment.
pub(crate) type ItemRoutes = Arc<RwLock<HashMap<u32, u64>>>;

#[derive(Default)]
pub(super) struct ItemKeys {
    saved: Vec<ItemHotkey>,
    routes: ItemRoutes,
    generation: u64,
    undo: Option<ItemHotkey>,
}

impl ItemKeys {
    fn publish(&mut self, key: HotKey) {
        self.generation = self.generation.wrapping_add(1);
        self.routes
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.id(), self.generation);
    }

    fn withdraw(&mut self, key: HotKey) {
        self.routes
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key.id());
    }
}

impl HostShellHandles {
    pub(crate) fn item_routes(&self) -> ItemRoutes {
        self.item_keys.routes.clone()
    }

    pub(crate) fn item_bindings(&self) -> &[ItemHotkey] {
        &self.item_keys.saved
    }

    pub(crate) fn item_undo(&self) -> Option<ItemHotkey> {
        self.item_keys.undo.clone()
    }

    pub(crate) fn registered_item(&self, id: u32, generation: u64) -> Option<&ItemHotkey> {
        let routes = self.item_keys.routes.read().ok()?;
        if routes.get(&id) != Some(&generation) {
            return None;
        }
        self.item_keys
            .saved
            .iter()
            .find(|item| parse_key(&item.key).is_ok_and(|k| k.id() == id))
    }

    pub(crate) fn item_registered(&self, item: &ItemHotkey) -> bool {
        parse_key(&item.key).is_ok_and(|k| {
            self.item_keys
                .routes
                .read()
                .is_ok_and(|map| map.contains_key(&k.id()))
        })
    }

    pub(crate) fn item_key_owner(&self, input: &str) -> Option<&ItemHotkey> {
        let key = parse_key(input).ok()?;
        self.item_keys
            .saved
            .iter()
            .find(|item| parse_key(&item.key) == Ok(key))
    }

    pub(crate) fn suggest_key(&self, avoid: &str) -> Option<String> {
        [
            "Ctrl+Shift+F11",
            "Ctrl+Shift+F10",
            "Ctrl+Shift+F9",
            "Ctrl+Alt+F8",
        ]
        .into_iter()
        .find(|input| {
            parse_key(input) != parse_key(avoid)
                && self.active != parse_key(input).ok()
                && self.item_key_owner(input).is_none()
        })
        .map(String::from)
    }

    pub(crate) fn restore_item_hotkeys(&mut self, items: Vec<ItemHotkey>) {
        for item in items {
            if self.item_key_owner(&item.key).is_some()
                || self.item_keys.saved.iter().any(|s| s.id == item.id)
            {
                continue;
            }
            if let Ok(key) = parse_key(&item.key)
                && self.active != Some(key)
                && self.registrar.as_ref().is_some_and(|r| r.register(key))
            {
                self.item_keys.publish(key);
            }
            // Keep failed registrations visible for repair or removal.
            self.item_keys.saved.push(item);
        }
    }

    /// An empty chord removes this target. Keep the prior registration on conflicts.
    pub(crate) fn change_item_hotkey(
        &mut self,
        mut item: ItemHotkey,
        undo: bool,
        save: impl FnOnce(&[ItemHotkey]) -> bool,
    ) -> Result<(), String> {
        let current = self
            .item_keys
            .saved
            .iter()
            .find(|s| s.id == item.id)
            .cloned();
        let old = current
            .as_ref()
            .filter(|s| self.item_registered(s))
            .and_then(|s| parse_key(&s.key).ok());
        let new = if item.key.is_empty() {
            None
        } else {
            let key = parse_key(&item.key)?;
            if self.active == Some(key) {
                return Err(msg::item_key_taken("DoTools"));
            }
            if let Some(owner) = self.item_key_owner(&item.key)
                && owner.id != item.id
            {
                return Err(msg::item_key_taken(crate::launcher::single_line(
                    &owner.title,
                )));
            }
            item.key = key_name(key);
            Some(key)
        };
        let mut updated = self.item_keys.saved.clone();
        updated.retain(|s| s.id != item.id);
        if new.is_some() {
            updated.push(item.clone());
        }
        let registrar = self.registrar.as_ref();
        if new != old {
            if let Some(key) = new {
                let mgr = registrar.ok_or_else(msg::no_registrar)?;
                mgr.try_register(key).map_err(|e| {
                    if e == msg::conflict_key() {
                        msg::other_app_key()
                    } else {
                        e
                    }
                })?;
            }
            if let Some(key) = old
                && let Some(mgr) = registrar
                && !mgr.unregister(key)
            {
                if let Some(new) = new {
                    mgr.unregister(new);
                }
                return Err(msg::release_key().into());
            }
        }
        if !save(&updated) {
            if new != old
                && let Some(mgr) = registrar
            {
                if let Some(key) = new {
                    mgr.unregister(key);
                }
                if let Some(key) = old
                    && !mgr.register(key)
                {
                    self.item_keys.withdraw(key);
                }
            }
            return Err(msg::save_key_error().into());
        }
        if let Some(key) = old {
            self.item_keys.withdraw(key);
        }
        self.item_keys.saved = updated;
        self.item_keys.undo = if undo {
            None
        } else {
            Some(current.unwrap_or_else(|| {
                item.key.clear();
                item
            }))
        };
        if let Some(key) = new {
            self.item_keys.publish(key);
        }
        Ok(())
    }
}
