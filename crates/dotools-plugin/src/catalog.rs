use dotools_platform::DiscoveredApp;
use dotools_protocol::{
    ActionSpec, DomainError, DomainResult, ErrorCode, PluginManifest, TriggerSpec,
};
use dotools_search::{AppBindings, binding_key};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

/// The host supplies a complete snapshot. A manifest can refer to a key, but
/// cannot supply its own mapping.
#[derive(Clone, Default)]
pub struct AppCatalog(Arc<RwLock<Snapshot>>);

#[derive(Default)]
struct Snapshot {
    apps: HashMap<String, DiscoveredApp>,
    bindings: HashMap<String, String>,
    initials: HashMap<String, String>,
}

/// A manifest field overlaps a search for an installed application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConflict {
    pub field: String,
    pub application: String,
}

enum Overlap {
    New,
    Existing,
    Initials,
}

#[derive(PartialEq)]
enum Role {
    Name,
    Keyword,
    Prefix,
    Alias,
}

fn fields(manifest: &PluginManifest) -> Vec<(Role, String, String)> {
    let mut fields = vec![(Role::Name, binding_key(&manifest.name), "/name".to_string())];
    for (i, trigger) in manifest.triggers.iter().enumerate() {
        if let TriggerSpec::Keyword { keywords } | TriggerSpec::Prefix { keywords, .. } = trigger {
            for (j, keyword) in keywords.iter().enumerate() {
                let role = if matches!(trigger, TriggerSpec::Prefix { .. }) {
                    Role::Prefix
                } else {
                    Role::Keyword
                };
                fields.push((
                    role,
                    binding_key(keyword),
                    format!("/triggers/{i}/keywords/{j}"),
                ));
            }
        }
    }
    for key in ["alias", "aliases"] {
        if let Some(value) = manifest.metadata.get(key) {
            for alias in value.split(',') {
                fields.push((Role::Alias, binding_key(alias), format!("/metadata/{key}")));
            }
        }
    }
    fields
}

impl AppCatalog {
    pub fn conflict(&self, manifest: &PluginManifest) -> DomainResult<Option<AppConflict>> {
        Ok(self
            .overlaps(manifest, None)?
            .into_iter()
            .next()
            .map(|(app, _)| app))
    }

    pub(crate) fn check_bindings(
        &self,
        manifest: &PluginManifest,
        previous: Option<&PluginManifest>,
        warnings: &mut Vec<String>,
    ) -> DomainResult<Vec<String>> {
        let mut conflicts = Vec::new();
        for (AppConflict { field, application }, kind) in self.overlaps(manifest, previous)? {
            match kind {
                Overlap::New => conflicts.push(format!(
                    "{field} conflicts with installed application {application}"
                )),
                Overlap::Initials => warnings.push(format!(
                    "{field} matches the pinyin initials of {application}. The application ranks first."
                )),
                Overlap::Existing => warnings.push(format!(
                    "{field} overlaps with installed application {application}. The application ranks first."
                )),
            }
        }
        Ok(conflicts)
    }

    fn overlaps(
        &self,
        manifest: &PluginManifest,
        previous: Option<&PluginManifest>,
    ) -> DomainResult<Vec<(AppConflict, Overlap)>> {
        let prior = previous.map(fields).unwrap_or_default();
        let apps = self.0.read().map_err(|_| unavailable())?;
        Ok(fields(manifest)
            .into_iter()
            .filter_map(|(role, key, field)| {
                // An exact match always takes precedence over another app's initials.
                // Reordering keywords is harmless, but promoting an alias to a name
                // or a prefix must pass the same checks as a newly added binding.
                let exact = apps.bindings.get(&key);
                let application = exact.or_else(|| apps.initials.get(&key))?;
                let kind = if exact.is_none() {
                    Overlap::Initials
                } else if prior
                    .iter()
                    .any(|(old_role, old_key, _)| *old_role == role && *old_key == key)
                {
                    Overlap::Existing
                } else {
                    Overlap::New
                };
                Some((
                    AppConflict {
                        field,
                        application: application.clone(),
                    },
                    kind,
                ))
            })
            .collect())
    }

    pub fn replace(&self, apps: &[DiscoveredApp]) -> DomainResult<()> {
        self.replace_counted(apps).map(|_| ())
    }

    /// Publish the new catalog and count added, changed and removed application IDs.
    pub fn replace_counted(&self, apps: &[DiscoveredApp]) -> DomainResult<usize> {
        let mut entries = Snapshot::default();
        for app in apps {
            if app.app_id.is_empty()
                || app.path.is_empty()
                || entries
                    .apps
                    .insert(app.app_id.clone(), app.clone())
                    .is_some()
            {
                return Err(DomainError::new(
                    ErrorCode::ValidationFailed,
                    "duplicate or invalid discovered application",
                ));
            }
        }
        // Discovery order can change without any user-visible changes. Compare
        // whole records, including localized names, icons and launch paths.
        if self.0.read().map_err(|_| unavailable())?.apps == entries.apps {
            return Ok(0);
        }
        for app in apps {
            for name in app.search_names() {
                let bindings = AppBindings::new(&name);
                for key in bindings.names {
                    entries
                        .bindings
                        .entry(key)
                        .or_insert_with(|| app.name.clone());
                }
                for key in bindings.initials {
                    entries
                        .initials
                        .entry(key)
                        .or_insert_with(|| app.name.clone());
                }
            }
        }
        let mut live = self.0.write().map_err(|_| unavailable())?;
        let before = std::mem::replace(&mut *live, entries);
        let changed = live
            .apps
            .iter()
            .filter(|(id, app)| before.apps.get(*id) != Some(*app))
            .count()
            + before
                .apps
                .keys()
                .filter(|id| !live.apps.contains_key(*id))
                .count();
        Ok(changed)
    }

    pub fn lookup(&self, id: &str) -> DomainResult<DiscoveredApp> {
        self.lookup_for_launch(id, &[])
    }

    pub(crate) fn lookup_for_launch(
        &self,
        id: &str,
        args: &[String],
    ) -> DomainResult<DiscoveredApp> {
        let mut app = self
            .0
            .read()
            .map_err(|_| unavailable())?
            .apps
            .get(id)
            .cloned()
            .ok_or_else(|| {
                DomainError::new(
                    ErrorCode::NotFound,
                    "unknown application ID, search for the installed app again",
                )
            })?;
        app.path = app.plugin_target(args)?;
        Ok(app)
    }

    pub(crate) fn validate(&self, manifest: &PluginManifest) -> DomainResult<()> {
        for grant in &manifest.permissions {
            if let dotools_protocol::Permission::LaunchApp {
                allowed_apps,
                allowed_args,
            } = grant
            {
                for id in allowed_apps {
                    self.lookup_for_launch(id, allowed_args)?;
                }
            }
        }
        for action in crate::policy::actions(manifest) {
            if let ActionSpec::LaunchApp { app_id, args, .. } = action {
                self.lookup_for_launch(app_id, args)?;
            }
        }
        Ok(())
    }
}

fn unavailable() -> DomainError {
    DomainError::new(ErrorCode::Internal, "application catalog unavailable")
}
