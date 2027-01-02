use dotools_platform::DiscoveredApp;
use dotools_protocol::{
    ActionSpec, DomainError, DomainResult, ErrorCode, PluginManifest, TriggerSpec,
};
use dotools_search::{app_bindings, binding_key};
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
}

/// A manifest field would intercept a search for an installed application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConflict {
    pub field: String,
    pub application: String,
}

impl AppCatalog {
    pub fn conflict(&self, manifest: &PluginManifest) -> DomainResult<Option<AppConflict>> {
        let apps = self.0.read().map_err(|_| unavailable())?;
        let mut fields = vec![(binding_key(&manifest.name), "/name".to_string())];
        for (i, trigger) in manifest.triggers.iter().enumerate() {
            if let TriggerSpec::Keyword { keywords } | TriggerSpec::Prefix { keywords, .. } =
                trigger
            {
                for (j, keyword) in keywords.iter().enumerate() {
                    fields.push((binding_key(keyword), format!("/triggers/{i}/keywords/{j}")));
                }
            }
        }
        for key in ["alias", "aliases"] {
            if let Some(value) = manifest.metadata.get(key) {
                for alias in value.split(',') {
                    fields.push((binding_key(alias), format!("/metadata/{key}")));
                }
            }
        }
        Ok(fields.into_iter().find_map(|(key, field)| {
            apps.bindings.get(&key).map(|application| AppConflict {
                field,
                application: application.clone(),
            })
        }))
    }

    pub fn replace(&self, apps: &[DiscoveredApp]) -> DomainResult<()> {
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
            for name in app.search_names() {
                for key in app_bindings(&name) {
                    entries
                        .bindings
                        .entry(key)
                        .or_insert_with(|| app.name.clone());
                }
            }
        }
        *self.0.write().map_err(|_| unavailable())? = entries;
        Ok(())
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
