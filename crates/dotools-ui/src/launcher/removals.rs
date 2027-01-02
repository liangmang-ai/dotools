use super::{LauncherWindow, controls};
use dotools_protocol::{DomainError, ErrorCode};
use gpui::{Context, IntoElement, ParentElement, Styled, div, px, rgb};

pub(super) enum Removal {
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
        ErrorCode::RevisionConflict => "记录已被更新，请核对新版本后重试",
        ErrorCode::NotFound => "记录已不存在，已刷新列表",
        _ => &error.message,
    };
    format!("{action}失败 · {reason}")
}

impl LauncherWindow {
    pub(super) fn request_removal(&mut self, target: Removal, cx: &mut Context<Self>) {
        self.pending_removal = Some(target);
        cx.notify();
    }

    pub(super) fn confirm_removal(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.pending_removal.take() else {
            return;
        };
        let message = match target {
            Removal::UnpinnedClipboard => {
                let result = self.service.clear_unpinned_clipboard_ui();
                self.refresh_clipboard(cx);
                result.map(|n| format!("已清空 {n} 条非置顶剪贴板记录"))
            }
            Removal::Clipboard { id, .. } => {
                let result = self.service.delete_clipboard_entry_ui(&id);
                self.refresh_clipboard(cx);
                result.map(|_| "已删除所选剪贴板记录".into())
            }
            Removal::Reminder { id, revision, .. } => {
                let result = self.service.delete_reminder_ui(&id, revision);
                self.refresh_reminders_async(cx);
                result.map(|_| "已取消提醒".into())
            }
        };
        self.state.status_message = Some(message.unwrap_or_else(|error| failure("移除", error)));
        cx.notify();
    }

    pub(super) fn render_removal(
        &self,
        target: &Removal,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (warning, confirm) = match target {
            Removal::UnpinnedClipboard => (
                "清空全部未置顶的剪贴板记录？包括当前筛选范围以外的记录，无法撤销。".to_owned(),
                "确认清空",
            ),
            Removal::Clipboard { preview, .. } => (
                format!("删除这条剪贴板记录？此操作无法撤销。\n{preview}"),
                "确认删除",
            ),
            Removal::Reminder { title, .. } => (
                format!("取消这条提醒？后续将不再通知。\n{title}"),
                "确认取消提醒",
            ),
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
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .flex_shrink_0()
                    .child(controls::button(
                        "removal-cancel",
                        "返回",
                        cx,
                        |this, cx| {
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
