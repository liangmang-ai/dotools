use dotools_platform::DiscoveredApp;
use dotools_protocol::{
    ActionSpec, DomainError, DomainResult, ErrorCode, PluginManifest, TriggerSpec,
};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

/// The host supplies a complete snapshot. A manifest can refer to a key, but
/// cannot supply its own mapping.
#[derive(Clone, Default)]
pub struct AppCatalog(Arc<RwLock<HashMap<String, DiscoveredApp>>>);

/// A manifest field would intercept a search for an installed application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConflict {
    pub field: String,
    pub application: String,
}

impl AppCatalog {
    pub fn conflict(&self, manifest: &PluginManifest) -> DomainResult<Option<AppConflict>> {
        let apps = self.0.read().map_err(|_| unavailable())?;
        let mut fields = vec![(manifest.name.trim().to_lowercase(), "/name".to_string())];
        for (i, trigger) in manifest.triggers.iter().enumerate() {
            if let TriggerSpec::Keyword { keywords } | TriggerSpec::Prefix { keywords, .. } =
                trigger
            {
                for (j, keyword) in keywords.iter().enumerate() {
                    fields.push((
                        keyword.trim().to_lowercase(),
                        format!("/triggers/{i}/keywords/{j}"),
                    ));
                }
            }
        }
        for key in ["alias", "aliases"] {
            if let Some(value) = manifest.metadata.get(key) {
                for alias in value.split(',') {
                    fields.push((alias.trim().to_lowercase(), format!("/metadata/{key}")));
                }
            }
        }
        for app in apps.values() {
            for name in app.search_names() {
                let name = name.trim().to_lowercase();
                if !name.is_empty()
                    && let Some((_, field)) = fields.iter().find(|(key, _)| *key == name)
                {
                    return Ok(Some(AppConflict {
                        field: field.clone(),
                        application: app.name.clone(),
                    }));
                }
            }
        }
        Ok(None)
    }

    pub fn replace(&self, apps: &[DiscoveredApp]) -> DomainResult<()> {
        let mut entries = HashMap::new();
        for app in apps {
            if app.app_id.is_empty()
                || app.path.is_empty()
                || entries.insert(app.app_id.clone(), app.clone()).is_some()
            {
                return Err(DomainError::new(
                    ErrorCode::ValidationFailed,
                    "duplicate or invalid discovered application",
                ));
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
