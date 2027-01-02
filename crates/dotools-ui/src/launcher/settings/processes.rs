//! Local-only snapshot. Copy build info and MCP diagnostics never include
//! these rows. Refresh explicitly rather than sampling idle processes.
use super::*;
use dotools_core::ipc::ProcessSnapshot;

fn localized(zh: &'static str, en: &'static str) -> &'static str {
    if i18n::english() { en } else { zh }
}

fn memory(bytes: Option<u64>) -> String {
    let Some(bytes) = bytes else {
        return localized("内存不可用", "Memory unavailable").into();
    };
    let label = if cfg!(windows) {
        localized("工作集", "Working set")
    } else {
        localized("常驻内存", "Resident set")
    };
    format!("{label} {:.1} MiB", bytes as f64 / 1_048_576.)
}

impl LauncherWindow {
    pub(super) fn process_panel(
        &self,
        state: &ProcessSnapshot,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let english = i18n::english();
        let time = state
            .at
            .with_timezone(&chrono::Local)
            .format("%H:%M:%S")
            .to_string();
        let host = localized("常驻宿主与原生界面", "Resident host and native UI");
        let title = localized("进程与连接", "Processes and connections");
        let count = state.proxies.len();
        let streams: usize = state.proxies.iter().map(|proxy| proxy.connections).sum();
        let active = state.active_runs;
        let worker_status = if english {
            format!(
                "Active declarative runs in the host · {active}. Script worker processes are disabled."
            )
        } else {
            format!("宿主内运行中的声明式任务 {active} 个。脚本工作进程未启用。")
        };
        let proxy_status = if english {
            format!("External MCP proxies · {count} running · {streams} open IPC connections")
        } else {
            format!("外部客户端启动的 MCP 代理 {count} 个 · 当前 IPC 连接 {streams} 条")
        };
        let mut panel = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(5.))
            .p(px(8.))
            .rounded(px(6.))
            .bg(rgb(self.theme.card))
            .text_xs()
            .text_color(rgb(self.theme.secondary))
            .debug_selector(|| "process-snapshot".into())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(self.theme.primary))
                            .child(format!("{title} · {time}")),
                    )
                    .child(controls::button(
                        "refresh-processes",
                        crate::messages::refresh(),
                        cx,
                        Self::refresh_diagnostics_async,
                    )),
            )
            .child(format!(
                "{host} · PID {} · {}",
                state.host_pid,
                memory(state.host_resident_bytes)
            ))
            .child(localized(
                "隐藏后复用同一界面，不额外启动渲染进程。退出 DoTools 会停止宿主。",
                "The UI reuses the host process while hidden. Quit DoTools to stop the host.",
            ))
            .child(worker_status)
            .child(
                div()
                    .text_color(rgb(self.theme.primary))
                    .child(proxy_status),
            );
        for proxy in &state.proxies {
            let name = plugin_details::quote(&proxy.label);
            let last = proxy
                .last_used
                .with_timezone(&chrono::Local)
                .format("%m-%d %H:%M:%S")
                .to_string();
            let label = localized("自报名称", "Reported name");
            let activity = localized("最近请求", "Last contact");
            panel = panel.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().truncate().child(format!("{label} {name}")))
                    .child(format!(
                        "{} · PID {} · {}",
                        proxy.client_id,
                        proxy.pid,
                        memory(proxy.resident_bytes)
                    ))
                    .child(format!("{activity} {last} · IPC {}", proxy.connections)),
            );
        }
        panel.child(localized(
            "仅列出近 24 小时内接入且仍在运行的已核验代理，最多 64 个。空闲时可能没有连接。请在所属客户端停用 DoTools MCP 或退出对应客户端来断开。内存包含共享页，各进程数值不宜相加。",
            "Shows up to 64 verified proxies active in the past 24 hours. Idle proxies can have no open connections. Disconnect by disabling DoTools MCP in the owning client or exiting that client. Memory may include shared pages. Do not add these values."
        ))
    }
}

#[test]
fn process_memory_distinguishes_missing_samples_from_zero() {
    assert!(!memory(None).contains("MiB"));
    assert!(memory(Some(1_572_864)).ends_with("1.5 MiB"));
}
