//! Ephemeral candidates for the desktop. Neither the search index nor history
//! receives these rows. Navigation re-derives the destination from current input.
use super::*;
use crate::builtins::DirectHint;
use dotools_protocol::ItemId;

pub(super) fn is_direct(item: &SearchItem) -> bool {
    item.id.0.starts_with("builtin:direct:") || item.badge.as_deref() == Some("direct-directory")
}

fn page(text: &str) -> Option<(&'static str, &'static str)> {
    match text.to_ascii_lowercase().as_str() {
        "蓝牙" | "bluetooth" | "蓝牙设置" | "lanya" => {
            Some(("bluetooth", "ms-settings:bluetooth"))
        }
        "夜间模式" | "夜间灯光" | "夜灯" | "night light" | "nightlight" | "night mode" => {
            Some(("nightlight", "ms-settings:nightlight"))
        }
        "声音" | "音量" | "声音设置" | "声效" | "sound" | "audio" | "volume" => {
            Some(("sound", "ms-settings:sound"))
        }
        _ => None,
    }
}

fn row(command: &str, label: &str, action: ActionSpec) -> SearchItem {
    let id = format!("builtin:direct:{command}");
    SearchItem {
        id: ItemId::new(id.clone()),
        kind: ItemKind::BuiltinCommand,
        target: ItemTarget::Builtin { command_id: id },
        title: command.to_owned(),
        subtitle: Some(label.to_owned()),
        shortcut_label: None,
        launch_preview: None,
        launch_manifest_digest: None,
        source_hint: None,
        icon: None,
        badge: None,
        stale: false,
        primary_action: action,
        secondary_actions: Vec::new(),
    }
}

#[cfg(windows)]
fn directory(text: &str) -> Result<Option<SearchItem>, DirectHint> {
    let path = if text.starts_with('"') || text.ends_with('"') {
        text.strip_prefix('"')
            .and_then(|p| p.strip_suffix('"'))
            .ok_or(DirectHint::LocalDirectory)?
    } else {
        text
    };
    dotools_platform::apps::check_local_directory(Path::new(path)).map_err(|error| match error
        .kind()
    {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => DirectHint::Missing,
        std::io::ErrorKind::PermissionDenied => DirectHint::Denied,
        _ => DirectHint::LocalDirectory,
    })?;
    let mut item = row(
        "directory",
        path,
        ActionSpec::OpenPath {
            path: path.to_owned(),
        },
    );
    item.kind = ItemKind::Directory;
    item.id = ItemId::new(format!("path:{path}"));
    item.target = ItemTarget::Directory {
        path: path.to_owned(),
    };
    item.title = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_owned();
    item.badge = Some("direct-directory".into());
    Ok(Some(item))
}

pub(super) fn candidate(raw: &str) -> Result<Option<SearchItem>, DirectHint> {
    let text = raw.trim();
    if text.is_empty() || raw.chars().any(dotools_protocol::is_unsafe_display_char) {
        return Ok(None);
    }
    if let Some((name, uri)) = page(text) {
        if !cfg!(windows) {
            return Err(DirectHint::Unsupported);
        }
        return Ok(Some(row(
            name,
            uri,
            ActionSpec::PromptHandover {
                message: name.to_owned(),
            },
        )));
    }
    #[cfg(windows)]
    {
        let path = text.trim_matches('"');
        if path.as_bytes().get(1) == Some(&b':') || path.starts_with(['\\', '/']) {
            return directory(text);
        }
    }
    if let Some((scheme, rest)) = text.split_once("://") {
        if !scheme.eq_ignore_ascii_case("https")
            || rest.starts_with(['/', '?', '#'])
            || rest
                .split(['/', '?', '#'])
                .next()
                .is_some_and(|authority| authority.contains('@'))
            || text.chars().any(char::is_whitespace)
        {
            return Err(DirectHint::Https);
        }
        let normalized = format!("https://{rest}");
        let label = dotools_protocol::https_destination(&normalized).ok_or(DirectHint::Https)?;
        let url = url::Url::parse(&normalized).map_err(|_| DirectHint::Https)?;
        return Ok(Some(row(
            "https",
            &label,
            ActionSpec::OpenUrl { url: url.into() },
        )));
    }
    // Parsing a prospective host is purely local and does not resolve DNS.
    if !text.contains(char::is_whitespace)
        && text.contains('.')
        && url::Url::parse(&format!("https://{text}"))
            .ok()
            .and_then(|url| url.domain().map(|d| d.contains('.')))
            .unwrap_or(false)
    {
        return Err(DirectHint::Https);
    }
    Ok(None)
}

impl AppService {
    pub(super) fn activate_direct(
        &self,
        item: &SearchItem,
        input: &str,
    ) -> DomainResult<ActionExecutionResult> {
        let changed = || DomainError::new(ErrorCode::RevisionConflict, "launcher input changed");
        let current = candidate(input)
            .map_err(|hint| {
                let code = match hint {
                    DirectHint::Denied => ErrorCode::PermissionDenied,
                    DirectHint::Missing => ErrorCode::NotFound,
                    _ => ErrorCode::ValidationFailed,
                };
                DomainError::new(code, "destination unavailable")
            })?
            .ok_or_else(changed)?;
        if current.id != item.id
            || current.target != item.target
            || current.primary_action != item.primary_action
        {
            return Err(changed());
        }
        let (destination, directory) = match &current.primary_action {
            ActionSpec::OpenUrl { url } => (url.as_str(), false),
            ActionSpec::OpenPath { path } => (path.as_str(), true),
            ActionSpec::PromptHandover { .. } => (page(input.trim()).ok_or_else(changed)?.1, false),
            _ => return Err(changed()),
        };
        self.platform_actions
            .navigate_local(destination, directory)?;
        Ok(ActionExecutionResult {
            outcome: ExecutionOutcome::Succeeded,
            message: "Navigation requested".into(),
            operation_id: None,
        })
    }
}
