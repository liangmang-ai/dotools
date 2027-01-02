use super::*;
use dotools_protocol::{DomainError, ErrorCode, MAX_PLUGIN_NAME_CHARS, MAX_TRIGGER_KEYWORD_CHARS};

// Keep a reason, not the host's diagnostics (which may contain user data)
// or translated text that would go stale on a language change.
#[derive(Clone, Copy)]
pub(super) enum Failure {
    Required(usize),
    Name,
    Keyword,
    Url,
    HttpsOnly,
    Conflict,
    Validation(ErrorCode),
    Creation(ErrorCode),
    Interrupted,
}

impl Failure {
    fn validation(form: &crate::state::ShortcutFormState, error: &DomainError) -> Self {
        if let Some(index) = [&form.name, &form.keyword, &form.url]
            .iter()
            .position(|s| s.trim().is_empty())
        {
            return Self::Required(index);
        }
        if error.message == labels::HTTPS_ONLY {
            return Self::HttpsOnly;
        }
        for issue in &error.issues {
            match issue.path.as_str() {
                "/name" => return Self::Name,
                path if path.starts_with("/triggers") => return Self::Keyword,
                "/action/url" => return Self::Url,
                _ => {}
            }
        }
        Self::Validation(error.code)
    }

    fn feedback(self) -> (Option<usize>, String) {
        use crate::messages as m;
        match self {
            Self::Required(index) => (
                Some(index),
                m::shortcut_required([m::name(), m::trigger_keyword(), m::target_url()][index]),
            ),
            Self::Name => (Some(0), m::shortcut_name_limit(MAX_PLUGIN_NAME_CHARS)),
            Self::Keyword => (
                Some(1),
                m::shortcut_keyword_limit(MAX_TRIGGER_KEYWORD_CHARS),
            ),
            Self::Url => (Some(2), m::invalid_shortcut_url().into()),
            Self::HttpsOnly => (Some(2), m::https_only().into()),
            Self::Conflict => (Some(1), m::keyword_taken().into()),
            Self::Validation(code) => (None, m::shortcut_validation(labels::error_code(code))),
            Self::Creation(code) => (None, m::create_error(labels::error_code(code))),
            Self::Interrupted => (None, m::create_interrupted().into()),
        }
    }
}

fn complete_https(text: &str) -> Option<String> {
    let text = text.trim();
    let authority = text.split(['/', '?', '#']).next()?;
    if !authority.contains('.')
        || authority.contains('@')
        || text.contains("://")
        || authority.starts_with('.')
        || authority.ends_with('.')
    {
        return None;
    }
    let url = format!("https://{text}");
    dotools_protocol::https_destination(&url).map(|_| url)
}

impl LauncherWindow {
    pub(super) fn shortcut_draft_changed(&mut self) {
        self.shortcut_edit_epoch = self.shortcut_edit_epoch.wrapping_add(1);
        self.shortcut_failure = None;
    }

    pub(super) fn restore_shortcut_failure(&mut self, cx: &mut Context<Self>) {
        self.state.status_message = None;
        if let Some(problem) = self.shortcut_failure {
            let (field, message) = problem.feedback();
            self.state.status_message = Some(message);
            if let Some(field) = field
                && !self.is_composing(cx)
            {
                self.focus_field(field, cx);
            }
        }
    }

    pub(super) fn submit_quick_shortcut(&mut self, cx: &mut Context<Self>) {
        if self.shortcut_busy || self.is_composing(cx) {
            return;
        }
        let submitted = self.shortcut_edit_epoch;
        let generation = self.view_generation;
        self.shortcut_failure = None;
        self.state.status_message = None;
        let manifest_json = match self.state.shortcut_form.build_manifest_json() {
            Ok(j) => j,
            Err(e) => {
                self.shortcut_failure = Some(Failure::validation(&self.state.shortcut_form, &e));
                self.restore_shortcut_failure(cx);
                cx.notify();
                return;
            }
        };
        self.shortcut_busy = true;
        cx.notify();
        let svc = self.service.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio.spawn(async move {
            let res =
                tokio::task::spawn_blocking(move || svc.create_local_shortcut_ui(&manifest_json))
                    .await;
            if let Ok(res) = res {
                let _ = tx.send(res);
            }
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |this, cx| {
                this.shortcut_busy = false;
                match result {
                    Ok(Ok(_)) => {
                        if this.shortcut_edit_epoch == submitted
                            && !(this.state.view == LauncherView::QuickShortcutForm
                                && this.is_composing(cx))
                        {
                            this.state.shortcut_form = Default::default();
                            this.shortcut_draft_changed();
                            if this.state.view == LauncherView::QuickShortcutForm
                                && generation == this.view_generation
                            {
                                this.tab_inputs.remove(&LauncherView::Search);
                                this.switch_view(LauncherView::Search, cx);
                                this.show_success(crate::messages::shortcut_created().into(), cx);
                            }
                        }
                    }
                    _ if this.shortcut_edit_epoch != submitted => {
                        // A failed save cannot apply to a draft edited or discarded in the meantime.
                        cx.notify();
                        return;
                    }
                    Ok(Err(e)) => {
                        this.shortcut_failure = Some(
                            if matches!(
                                e.code,
                                ErrorCode::RevisionConflict | ErrorCode::KeywordConflict
                            ) || e.message.starts_with("trigger keyword conflict:")
                            {
                                Failure::Conflict
                            } else {
                                Failure::Creation(e.code)
                            },
                        )
                    }
                    Err(_) => this.shortcut_failure = Some(Failure::Interrupted),
                }
                if this.shortcut_failure.is_some()
                    && this.state.view == LauncherView::QuickShortcutForm
                {
                    this.restore_shortcut_failure(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_quick_shortcut_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let url = self.state.shortcut_form.url.trim();
        let candidate = complete_https(url);
        let destination = dotools_protocol::https_destination(candidate.as_deref().unwrap_or(url));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .p(px(22.0))
            .gap(px(14.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(rgb(self.theme.primary))
                            .child(crate::messages::new_https()),
                    )
                    .child(
                        controls::button(
                            "manage-shortcuts",
                            crate::messages::manage(),
                            cx,
                            |this, cx| {
                                this.switch_view(LauncherView::Shortcuts, cx);
                            },
                        )
                        .rounded(px(8.))
                        .text_sm()
                        .bg(rgb(self.theme.card))
                        .text_color(rgb(self.theme.accent)),
                    ),
            )
            .child(self.render_field("sc-name", 0, cx))
            .child(self.render_field("sc-kw", 1, cx))
            .child(self.render_field("sc-url", 2, cx))
            .children(destination.map(|target| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .children(candidate.map(|_| {
                        controls::button(
                            "sc-complete-https",
                            crate::messages::complete_https(),
                            cx,
                            |this, cx| {
                                if !this.shortcut_busy
                                    && !this.is_composing(cx)
                                    && let Some(url) = complete_https(&this.state.shortcut_form.url)
                                {
                                    this.state.shortcut_form.url = url;
                                    this.shortcut_draft_changed();
                                    this.state.status_message = None;
                                    this.restore_tab_input(cx);
                                    this.focus_field(2, cx);
                                }
                            },
                        )
                    }))
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(rgb(self.theme.secondary))
                            .child(target),
                    )
            }))
            .child(
                controls::button(
                    "sc-submit",
                    if self.shortcut_busy {
                        crate::messages::creating()
                    } else {
                        crate::messages::create_shortcut()
                    },
                    cx,
                    Self::submit_quick_shortcut,
                )
                .mt(px(6.0))
                .flex()
                .items_center()
                .justify_center()
                .px(px(14.0))
                .py(px(10.0))
                .rounded(px(10.0))
                .bg(rgb(crate::theme::BLUE))
                .text_sm(),
            )
    }
}

#[test]
fn completion_never_replaces_explicit_schemes_or_displays_url_secrets() {
    for text in [
        "http://example.org",
        "file:///example.org",
        "//example.org",
        "user@example.org",
        "javascript:example.org",
        "localhost",
        "a b.org",
    ] {
        assert!(complete_https(text).is_none(), "{text}");
    }
    let input = format!(
        "github.com/liangmang-ai/{}/releases?key=private#token",
        "project".repeat(20)
    );
    let url = complete_https(&input).unwrap();
    let target = dotools_protocol::https_destination(&url).unwrap();
    assert!(
        target.starts_with("github.com/liangmang-ai/")
            && target.ends_with("/releases")
            && target.contains('…')
    );
    assert!(!target.contains("private") && !target.contains("token"));
}
