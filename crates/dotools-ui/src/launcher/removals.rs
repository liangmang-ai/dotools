use super::{LauncherWindow, controls};
use dotools_protocol::{DomainError, ErrorCode};
use gpui::{Context, IntoElement, ParentElement, StatefulInteractiveElement, Styled, div, px, rgb};

pub(super) enum Removal {
    Mcp {
        target: dotools_core::McpClientTarget,
        options: dotools_core::McpRemovalOptions,
    },
    UnpinnedClipboard,
    Clipboard {
        id: String,
        preview: String,
    },
    Reminder {
        id: String,
        title: String,
        revision: u64,
    },
}

pub(super) fn failure(action: &str, error: DomainError) -> String {
    let reason = match error.code {
        ErrorCode::RevisionConflict => crate::messages::changed_record(),
        ErrorCode::NotFound => crate::messages::removed_record(),
        _ => crate::labels::error(&error),
    };
    crate::messages::removal_failed(action, reason)
}

impl LauncherWindow {
    pub(super) fn request_removal(&mut self, target: Removal, cx: &mut Context<Self>) {
        self.button_focus = None;
        self.pending_removal = Some(target);
        cx.notify();
    }

    pub(super) fn confirm_removal(&mut self, cx: &mut Context<Self>) {
        self.button_focus = None;
        let Some(target) = self.pending_removal.take() else {
            return;
        };
        let message = match target {
            Removal::Mcp { target, options } => {
                self.uninstall_mcp_client(target, options, cx);
                cx.notify();
                return;
            }
            Removal::UnpinnedClipboard => {
                let result = self.service.clear_unpinned_clipboard_ui();
                self.refresh_clipboard(cx);
                result.map(crate::messages::cleared)
            }
            Removal::Clipboard { id, .. } => {
                let result = self.service.delete_clipboard_entry_ui(&id);
                self.refresh_clipboard(cx);
                result.map(|_| crate::messages::deleted_clipboard().into())
            }
            Removal::Reminder { id, revision, .. } => {
                let result = self.service.delete_reminder_ui(&id, revision);
                self.refresh_reminders_async(cx);
                result.map(|_| crate::messages::canceled_reminder().into())
            }
        };
        self.state.status_message =
            Some(message.unwrap_or_else(|error| failure(crate::messages::remove(), error)));
        cx.notify();
    }

    pub(super) fn render_removal(
        &self,
        target: &Removal,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (warning, confirm) = match target {
            Removal::Mcp { target, .. } => (
                crate::messages::remove_mcp_warning(target.display_name()),
                crate::messages::remove(),
            ),
            Removal::UnpinnedClipboard => (
                crate::messages::clear_warning().to_owned(),
                crate::messages::confirm_clear(),
            ),
            Removal::Clipboard { preview, .. } => (
                crate::messages::delete_warning(preview),
                crate::messages::confirm_delete(),
            ),
            Removal::Reminder { title, .. } => (
                crate::messages::cancel_warning(title),
                crate::messages::confirm_cancel(),
            ),
        };
        let identity_choice = if let Removal::Mcp { options, .. } = target {
            Some(
                controls::button(
                    "remove-mcp-identity",
                    if options.forget_identity {
                        crate::messages::forget_identity()
                    } else {
                        crate::messages::keep_identity()
                    },
                    cx,
                    |view, cx| {
                        if let Some(Removal::Mcp { options, .. }) = &mut view.pending_removal {
                            options.forget_identity = !options.forget_identity;
                            cx.notify();
                        }
                    },
                )
                .aria_selected(options.forget_identity),
            )
        } else {
            None
        };
        let backup_choice = if let Removal::Mcp { options, .. } = target {
            Some(
                controls::button(
                    "remove-mcp-backups",
                    if options.delete_backups {
                        crate::messages::delete_backups()
                    } else {
                        crate::messages::keep_backups()
                    },
                    cx,
                    |view, cx| {
                        if let Some(Removal::Mcp { options, .. }) = &mut view.pending_removal {
                            options.delete_backups = !options.delete_backups;
                            cx.notify();
                        }
                    },
                )
                .aria_selected(options.delete_backups),
            )
        } else {
            None
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .p(px(18.))
            .gap(px(14.))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .text_sm()
                    .text_color(rgb(self.theme.warning))
                    .child(warning),
            )
            .children(identity_choice)
            .children(backup_choice)
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .flex_shrink_0()
                    .child(controls::button(
                        "removal-cancel",
                        crate::messages::back(),
                        cx,
                        |this, cx| {
                            this.button_focus = None;
                            this.pending_removal = None;
                            cx.notify();
                        },
                    ))
                    .child(controls::button(
                        "removal-confirm",
                        confirm,
                        cx,
                        Self::confirm_removal,
                    )),
            )
    }
}
