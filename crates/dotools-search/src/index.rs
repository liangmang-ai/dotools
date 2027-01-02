use crate::{
    IndexConfig,
    files::FileIndex,
    matching::{Query, Terms},
};
use chrono::{DateTime, Utc};
use dotools_platform::DiscoveredApp;
use dotools_protocol::*;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    path::Path,
};

#[derive(Default)]
pub struct SearchIndex {
    catalog: HashMap<ItemId, Entry>,
    app_targets: HashMap<String, String>,
    disabled_keywords: HashSet<String>,
    ai_launches: HashMap<ItemId, Vec<ActionSpec>>,
    pub(crate) files: FileIndex,
}

struct Entry {
    item: SearchItem,
    title: Terms,
    aliases: Vec<(String, Terms)>,
    user_keywords: Vec<String>,
    app_bindings: Vec<String>,
    prefixes: Vec<String>,
    registered: bool,
    pin_order: Option<i64>,
    history: Option<(u64, DateTime<Utc>, bool)>,
}

impl Entry {
    fn new(item: SearchItem) -> Self {
        Self {
            title: Terms::new(&item.title),
            item,
            aliases: Vec::new(),
            user_keywords: Vec::new(),
            app_bindings: Vec::new(),
            prefixes: Vec::new(),
            registered: false,
            pin_order: None,
            history: None,
        }
    }

    fn rank(&self, query: &mut Query, now: DateTime<Utc>) -> Option<Rank> {
        if query.text.is_empty() {
            return match self.pin_order {
                Some(order) => Some((2, order.saturating_neg())),
                None => self
                    .history
                    .map(|(_, used, _)| (1, used.timestamp_micros())),
            };
        }
        let (group, relevance) = self.match_rank(query)?;
        let frecency = self.history.map_or(0, |(count, used, _)| {
            let hours = (now - used).num_hours().max(0) as f64;
            ((24.0 + 14.0 * (count as f64).ln_1p()) / (1.0 + hours / 168.0)) as i64
        });
        let pinned = if self.pin_order.is_some() { 80 } else { 0 };
        let stale = if self.item.stale || self.history.is_some_and(|(_, _, stale)| stale) {
            200
        } else {
            0
        };
        Some((group, relevance + frecency + pinned - stale))
    }

    fn rank_without_history(&self, query: &mut Query) -> Option<Rank> {
        if !self.registered || query.text.is_empty() {
            return None;
        }
        self.match_rank(query)
    }

    fn match_rank(&self, query: &mut Query) -> Option<Rank> {
        if self.user_keywords.contains(&query.text) {
            return Some((5, 0));
        }
        if self.app_bindings.contains(&query.binding) {
            return Some((4, 0));
        }
        if self.aliases.iter().any(|(key, _)| *key == query.text) {
            return Some((
                if self.item.kind == ItemKind::Application {
                    4
                } else {
                    3
                },
                0,
            ));
        }
        if self.prefix_input(&query.text).is_some() {
            return Some((2, 0));
        }
        let mut best = query.score(&self.title);
        for (_, alias) in &self.aliases {
            best = best.max(query.score(alias));
        }
        Some((1, best?))
    }

    // Match whole words in the original query so case folding cannot change
    // slice offsets. The longest matching prefix leaves the shortest suffix.
    fn prefix_input<'a>(&self, query: &'a str) -> Option<&'a str> {
        self.prefixes
            .iter()
            .filter(|key| !key.is_empty())
            .filter_map(|key| {
                let mut rest = query.trim();
                for part in key.split_whitespace() {
                    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                    if rest[..end].to_lowercase() != part {
                        return None;
                    }
                    rest = rest[end..].trim_start();
                }
                Some(rest)
            })
            .min_by_key(|s| s.len())
    }

    fn render_without_history(&self, query: &str) -> SearchItem {
        let mut item = self.render(query);
        item.pinned = false;
        item.stale = false;
        item
    }

    fn render(&self, query: &str) -> SearchItem {
        let mut item = self.item.clone();
        item.pinned = self.pin_order.is_some();
        item.stale |= self.history.is_some_and(|(_, _, stale)| stale);
        if let ActionSpec::RunPlugin { input, .. } = &mut item.primary_action
            && let Some(rest) = self.prefix_input(query)
        {
            *input = Some(rest.to_owned());
        }
        item
    }
}

type Rank = (u8, i64);
type Ranked = (Rank, SearchItem);

impl SearchIndex {
    pub fn new(config: IndexConfig) -> Self {
        Self {
            catalog: HashMap::new(),
            app_targets: HashMap::new(),
            ai_launches: HashMap::new(),
            disabled_keywords: HashSet::new(),
            files: FileIndex::new(config),
        }
    }

    /// Host-managed items (including aliases) have priority over the file budget.
    pub fn upsert(&mut self, item: SearchItem, aliases: &[String]) {
        if private(item.kind) {
            return;
        }
        self.ai_launches.remove(&item.id);
        let mut entry = Entry::new(item);
        entry.registered = true;
        entry.aliases = aliases
            .iter()
            .filter(|s| !s.trim().is_empty())
            .map(|s| (s.trim().to_lowercase(), Terms::new(s.trim())))
            .collect();
        self.insert_registered(entry);
    }

    fn insert_registered(&mut self, mut entry: Entry) {
        if let Some(old) = self.catalog.get(&entry.item.id) {
            entry.history = old.history;
            entry.pin_order = old.pin_order;
        }
        if entry.item.pinned {
            entry.pin_order.get_or_insert(0);
        }
        self.catalog.insert(entry.item.id.clone(), entry);
    }

    /// Replace only the discovered applications. Preserve recent/pinned
    /// references to unavailable apps, but show them as stale.
    pub fn replace_apps(&mut self, snapshot: Self) {
        for entry in self.catalog.values_mut() {
            if entry.item.kind == ItemKind::Application {
                entry.registered = false;
                entry.item.stale = true;
                entry.aliases.clear();
                entry.app_bindings.clear();
            }
        }
        self.app_targets = snapshot.app_targets;
        for entry in snapshot.catalog.into_values() {
            if entry.item.kind == ItemKind::Application && entry.registered {
                self.insert_registered(entry);
            }
        }
        self.prune();
    }

    pub fn index_app(&mut self, app: &DiscoveredApp) -> ItemId {
        let id = ItemId::new(format!("app:{}:{}", app.app_id, app.path));
        let target = ItemTarget::Application {
            app_id: app.app_id.clone(),
            path: app.path.clone(),
        };
        let mut item = make_item(
            id.clone(),
            ItemKind::Application,
            app.localized_name.as_ref().unwrap_or(&app.name).clone(),
            None,
            target,
        );
        item.icon = app.icon.clone();
        self.app_targets
            .insert(app.app_id.clone(), format!("{} ({})", item.title, app.path));
        let names = app.search_names();
        self.upsert(item, &names);
        self.catalog.get_mut(&id).expect("indexed app").app_bindings = names
            .iter()
            .flat_map(|name| crate::app_bindings(name))
            .collect();
        id
    }

    /// Only call with a verified active manifest. Drafts never enter the catalog.
    pub fn index_plugin(&mut self, m: &PluginManifest) -> ItemId {
        self.index_plugin_with_origin(m, PluginOrigin::Community)
    }

    /// Origin must come from the host's active record, never manifest metadata.
    pub fn index_plugin_with_origin(&mut self, m: &PluginManifest, origin: PluginOrigin) -> ItemId {
        let id = ItemId::new(format!("plugin:{}", m.id));
        let kind = match m.kind {
            PluginKind::Shortcut => ItemKind::Shortcut,
            PluginKind::Workflow => ItemKind::Workflow,
            PluginKind::Plugin => ItemKind::Plugin,
        };
        let mut item = make_item(
            id.clone(),
            kind,
            m.name.clone(),
            m.description.clone(),
            ItemTarget::Plugin {
                plugin_id: m.id.clone(),
            },
        );
        // Compute this once at registration, not per keystroke. A malformed
        // snapshot cannot acquire a launch binding and fails closed on use.
        item.launch_manifest_digest = canonical_manifest_json_and_hash(m)
            .ok()
            .map(|(_, digest)| digest);
        let mut label = m.shortcut_label();
        if origin == PluginOrigin::AiCreated
            && let Some(url) = &mut label.destination
        {
            *url = format!("AI · {url}");
        }
        item.shortcut_label = Some(label);
        item.icon = m.icon.clone();
        if origin == PluginOrigin::AiCreated {
            // Authenticated provenance must precede any author-supplied text.
            let detail = m
                .description
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&m.id);
            item.subtitle = Some(format!("AI · {detail}"));
        }
        let mut aliases = Vec::new();
        let mut prefixes = Vec::new();
        let mut user_keywords = Vec::new();
        for trigger in &m.triggers {
            match trigger {
                TriggerSpec::Keyword { keywords } => {
                    aliases.extend(keywords.iter().cloned());
                    if origin == PluginOrigin::UserManual {
                        user_keywords.extend(keywords.iter().map(|s| s.trim().to_lowercase()));
                    }
                }
                TriggerSpec::Prefix { keywords, .. } => {
                    aliases.extend(keywords.iter().cloned());
                    prefixes.extend(keywords.iter().map(|s| s.trim().to_lowercase()));
                }
                _ => {}
            }
        }
        for key in ["alias", "aliases"] {
            if let Some(value) = m.metadata.get(key) {
                aliases.extend(value.split(',').map(str::to_owned));
            }
        }
        self.upsert(item, &aliases);
        if origin == PluginOrigin::AiCreated && m.has_high_risk_permissions() {
            let launches: Vec<_> = m
                .action
                .iter()
                .chain(
                    m.workflow
                        .iter()
                        .flat_map(|w| w.steps.iter().map(|s| &s.action)),
                )
                .filter(|action| {
                    matches!(
                        action,
                        ActionSpec::LaunchApp { .. }
                            | ActionSpec::OpenPath { .. }
                            | ActionSpec::OpenUrl { .. }
                            | ActionSpec::SearchTemplate { .. }
                    )
                })
                .cloned()
                .collect();
            if !launches.is_empty() {
                self.ai_launches.insert(id.clone(), launches);
            }
        }
        let entry = self.catalog.get_mut(&id).expect("indexed plugin");
        entry.prefixes = prefixes;
        entry.user_keywords = user_keywords;
        id
    }

    pub fn remove(&mut self, id: &ItemId) {
        self.ai_launches.remove(id);
        if let Some(entry) = self.catalog.get_mut(id) {
            entry.registered = false;
            entry.item.stale = true;
            entry.aliases.clear();
            entry.prefixes.clear();
            entry.user_keywords.clear();
            self.prune();
        }
    }

    /// Removes all registered plugin/shortcut/workflow entries before a clean re-index.
    pub fn clear_plugins(&mut self) {
        self.disabled_keywords.clear();
        self.ai_launches.clear();
        for entry in self.catalog.values_mut() {
            if matches!(
                entry.item.kind,
                ItemKind::Plugin | ItemKind::Shortcut | ItemKind::Workflow
            ) {
                entry.registered = false;
                entry.aliases.clear();
                entry.prefixes.clear();
                entry.user_keywords.clear();
            }
        }
        self.prune();
    }

    /// Keep only normalized trigger words for the local launcher. Disabled
    /// manifests never enter the searchable catalog or its history.
    pub fn register_disabled_keywords(&mut self, words: impl IntoIterator<Item = String>) {
        self.disabled_keywords.extend(
            words
                .into_iter()
                .map(|word| word.trim().to_lowercase())
                .filter(|word| !word.is_empty()),
        );
    }

    /// An exact active binding may still be used. Bring it to the front if
    /// frequency or a pin would otherwise put a fuzzy result ahead of it.
    pub fn guard_disabled_keyword(&self, text: &str, rows: &mut [SearchItem]) -> bool {
        if self.disabled_keywords.is_empty()
            || !self.disabled_keywords.contains(&text.trim().to_lowercase())
        {
            return false;
        }
        let query = Query::new(text);
        let exact = rows.iter().position(|item| {
            !item.stale
                && (item.title.trim().to_lowercase() == query.text
                    || self.catalog.get(&item.id).is_some_and(|entry| {
                        entry.user_keywords.contains(&query.text)
                            || entry.app_bindings.contains(&query.binding)
                            || entry.aliases.iter().any(|(key, _)| *key == query.text)
                    }))
        });
        if let Some(index) = exact {
            rows[..=index].rotate_right(1);
            false
        } else {
            true
        }
    }

    /// Mark missing history or pinned targets after a host-side availability
    /// check. No filesystem or platform calls run on the query path.
    pub fn mark_stale(&mut self, id: &ItemId, stale: bool) {
        if let Some(entry) = self.catalog.get_mut(id) {
            entry.item.stale = stale;
            if let Some((_, _, old)) = &mut entry.history {
                *old = stale;
            }
        }
    }

    /// Replace both snapshots after storage mutations. A missing history row
    /// removes its entire frecency weight, independently of pinned state.
    pub fn set_recent(&mut self, history: &[HistoryEntry], pins: &[PinnedItem]) {
        self.catalog.retain(|_, e| e.registered);
        for entry in self.catalog.values_mut() {
            entry.history = None;
            entry.pin_order = None;
        }
        for pin in pins.iter().filter(|p| !private(p.kind)) {
            let entry = self.catalog.entry(pin.item_id.clone()).or_insert_with(|| {
                Entry::new(make_item(
                    pin.item_id.clone(),
                    pin.kind,
                    pin.title.clone(),
                    pin.subtitle.clone(),
                    pin.target.clone(),
                ))
            });
            entry.pin_order = Some(pin.sort_order);
        }
        for h in history
            .iter()
            .filter(|h| !private(h.kind) && h.use_count > 0)
        {
            let entry = self.catalog.entry(h.item_id.clone()).or_insert_with(|| {
                Entry::new(make_item(
                    h.item_id.clone(),
                    h.kind,
                    h.title.clone(),
                    h.subtitle.clone(),
                    h.target.clone(),
                ))
            });
            entry.history = Some((h.use_count, h.last_used_at, h.stale));
        }
    }

    /// In-memory mirror only. Core owns persistence and should apply the same gate.
    pub fn record_execution(
        &mut self,
        item: &SearchItem,
        outcome: ExecutionOutcome,
        privacy_mode: bool,
    ) -> bool {
        if outcome != ExecutionOutcome::Succeeded || privacy_mode || private(item.kind) {
            return false;
        }
        let entry = self
            .catalog
            .entry(item.id.clone())
            .or_insert_with(|| Entry::new(item.clone()));
        let count = entry.history.map_or(1, |(n, _, _)| n.saturating_add(1));
        // A successful retry proves a previously missing target is available.
        entry.item.stale = false;
        entry.history = Some((count, Utc::now(), false));
        true
    }

    pub fn set_pinned(&mut self, item: &SearchItem, order: Option<i64>) {
        if private(item.kind) {
            return;
        }
        self.catalog
            .entry(item.id.clone())
            .or_insert_with(|| Entry::new(item.clone()))
            .pin_order = order;
        self.prune();
    }

    pub fn remove_history(&mut self, id: &ItemId) {
        if let Some(entry) = self.catalog.get_mut(id) {
            entry.history = None;
        }
        self.prune();
    }

    pub fn clear_history(&mut self) {
        for entry in self.catalog.values_mut() {
            entry.history = None;
        }
        self.prune();
    }

    fn prune(&mut self) {
        self.catalog
            .retain(|_, e| e.registered || e.pin_order.is_some() || e.history.is_some());
    }

    pub fn search(&self, text: &str, limit: usize) -> Vec<SearchItem> {
        self.search_filtered(text, limit, true, |_| true)
    }

    /// Searches ONLY registered catalog entries and indexed files WITHOUT using history
    /// frecency or pin weights that could disclose activity to unauthorized clients.
    pub fn search_without_history(&self, text: &str, limit: usize) -> Vec<SearchItem> {
        self.search_filtered(text, limit, false, |_| true)
    }

    /// Exclude unavailable kinds before scoring, deduplication and top-K selection.
    pub fn search_filtered(
        &self,
        text: &str,
        limit: usize,
        history: bool,
        allow: impl Fn(ItemKind) -> bool,
    ) -> Vec<SearchItem> {
        self.ranked_filtered(text, limit, history, allow)
            .into_iter()
            .map(|(_, mut item)| {
                self.bind_plugin_launch(&mut item);
                item
            })
            .collect()
    }

    /// Resolve an old pin or history ID by its actual plugin target. A stale
    /// stored title must never be paired with a fresh launch binding.
    pub fn bind_plugin_launch(&self, item: &mut SearchItem) {
        let ItemTarget::Plugin { plugin_id } = &item.target else {
            return;
        };
        let canonical;
        let id = if item.launch_manifest_digest.is_none() {
            canonical = ItemId::new(format!("plugin:{plugin_id}"));
            let Some(entry) = self
                .catalog
                .get(&canonical)
                .filter(|entry| entry.registered)
            else {
                return;
            };
            item.launch_manifest_digest
                .clone_from(&entry.item.launch_manifest_digest);
            item.title.clone_from(&entry.item.title);
            item.subtitle.clone_from(&entry.item.subtitle);
            &canonical
        } else {
            &item.id
        };
        // Resolve against the current app snapshot, including apps
        // discovered after plugin indexing. Never read files here.
        if let Some(actions) = self.ai_launches.get(id) {
            let targets = actions
                .iter()
                .map(|action| match action {
                    ActionSpec::LaunchApp { app_id, args, .. } => {
                        let target = self.app_targets.get(app_id).unwrap_or(app_id);
                        if args.is_empty() {
                            target.clone()
                        } else {
                            format!("{target} {args:?}")
                        }
                    }
                    ActionSpec::OpenPath { path } => path.clone(),
                    ActionSpec::OpenUrl { url } => url.clone(),
                    ActionSpec::SearchTemplate { url_template, .. } => url_template.clone(),
                    _ => unreachable!("only launch actions are retained"),
                })
                .collect::<Vec<_>>();
            item.launch_preview = Some(format!("AI · {}", targets.join(" → ")));
        }
    }

    fn ranked_filtered(
        &self,
        text: &str,
        limit: usize,
        history: bool,
        allow: impl Fn(ItemKind) -> bool,
    ) -> Vec<Ranked> {
        if limit == 0 || (!history && text.trim().is_empty()) {
            return Vec::new();
        }
        let mut query = Query::new(text);
        let now = Utc::now();
        let mut rows = Vec::new();
        let mut paths = HashSet::new();
        for entry in self.catalog.values() {
            if !allow(entry.item.kind) {
                continue;
            }
            let rank = if history {
                entry.rank(&mut query, now)
            } else {
                entry.rank_without_history(&mut query)
            };
            if let Some(rank) = rank {
                if let Some(path) = file_target(&entry.item) {
                    paths.insert(path);
                }
                let item = if history {
                    entry.render(text)
                } else {
                    entry.render_without_history(text)
                };
                rows.push((rank, item));
            }
        }
        let include_files = allow(ItemKind::File);
        let include_dirs = allow(ItemKind::Directory);
        if !query.text.is_empty() && (include_files || include_dirs) {
            // Rank borrowed filenames, then allocate UI models for only the top K.
            let mut files = Vec::new();
            for (path, (terms, is_dir)) in self.files.hot.iter() {
                if (*is_dir && !include_dirs) || (!is_dir && !include_files) {
                    continue;
                }
                if let Some(score) = query.score(terms)
                    && !paths.contains(path.as_path())
                {
                    files.push((Reverse(score), path, *is_dir));
                }
            }
            if files.len() > limit {
                files.select_nth_unstable(limit);
                files.truncate(limit);
            }
            rows.extend(
                files
                    .into_iter()
                    .map(|(Reverse(score), path, is_dir)| ((1, score), file_item(path, is_dir))),
            );
        }
        sort_rows(&mut rows);
        dedup(&mut rows);
        rows.truncate(limit);
        rows
    }
}

fn sort_rows(rows: &mut [Ranked]) {
    let is_path = |row: &SearchItem| matches!(row.kind, ItemKind::File | ItemKind::Directory);
    rows.sort_unstable_by(|(ar, a), (br, b)| {
        br.cmp(ar)
            .then_with(|| is_path(a).cmp(&is_path(b)))
            .then_with(|| a.title.chars().count().cmp(&b.title.chars().count()))
            .then_with(|| a.id.0.cmp(&b.id.0))
    });
}

fn dedup(rows: &mut Vec<Ranked>) {
    let mut ids = HashSet::new();
    let mut targets = HashSet::new();
    rows.retain(|(_, item)| ids.insert(item.id.clone()) && targets.insert(item.target.clone()));
}

fn private(kind: ItemKind) -> bool {
    matches!(kind, ItemKind::Clipboard | ItemKind::Reminder)
}

fn file_target(item: &SearchItem) -> Option<&Path> {
    match &item.target {
        ItemTarget::File { path } | ItemTarget::Directory { path } => Some(Path::new(path)),
        _ => None,
    }
}

pub(crate) fn file_item(path: &Path, is_dir: bool) -> SearchItem {
    let title = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let path = path.to_string_lossy().into_owned();
    let (kind, target) = if is_dir {
        (
            ItemKind::Directory,
            ItemTarget::Directory { path: path.clone() },
        )
    } else {
        (ItemKind::File, ItemTarget::File { path: path.clone() })
    };
    make_item(
        ItemId::new(format!("path:{path}")),
        kind,
        title,
        None,
        target,
    )
}

fn make_item(
    id: ItemId,
    kind: ItemKind,
    title: String,
    subtitle: Option<String>,
    target: ItemTarget,
) -> SearchItem {
    let stale = matches!(target, ItemTarget::Builtin { .. });
    let (primary_action, source_hint) = match &target {
        ItemTarget::Application { app_id, path } => {
            // Phase 1 discovery can supply a display-name ID. Prefer the unique
            // discovered path when available, keeping the original ID in target.
            let launch = if path.is_empty() { app_id } else { path };
            (
                ActionSpec::LaunchApp {
                    app_id: launch.clone(),
                    args: Vec::new(),
                    if_running: IfRunningPolicy::Focus,
                },
                Some(path.clone()),
            )
        }
        ItemTarget::File { path } | ItemTarget::Directory { path } => (
            ActionSpec::OpenPath { path: path.clone() },
            Some(path.clone()),
        ),
        ItemTarget::Plugin { plugin_id } => (
            ActionSpec::RunPlugin {
                plugin_id: plugin_id.clone(),
                input: None,
            },
            Some(plugin_id.clone()),
        ),
        ItemTarget::Url { url } => (ActionSpec::OpenUrl { url: url.clone() }, Some(url.clone())),
        // An unregistered built-in cannot be reconstructed as a plugin call.
        ItemTarget::Builtin { .. } => (
            ActionSpec::PromptHandover {
                message: "Command unavailable".into(),
            },
            None,
        ),
    };
    SearchItem {
        id,
        kind,
        target,
        title,
        subtitle,
        source_hint,
        launch_preview: None,
        launch_manifest_digest: None,
        shortcut_label: None,
        icon: None,
        badge: None,
        pinned: false,
        stale,
        primary_action,
        secondary_actions: Vec::new(),
    }
}
