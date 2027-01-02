use super::*;

impl LauncherWindow {
    fn save_mcp_pairing(
        &mut self,
        session: String,
        identity: String,
        link: bool,
        cx: &mut Context<Self>,
    ) {
        if self.mcp.pairing_busy || self.mcp.grant_in_flight > 0 {
            self.state.status_message = Some("正在保存权限，请稍后重试。".into());
            cx.notify();
            return;
        }
        self.mcp.pairing_busy = true;
        self.mcp.pairing = None;
        let service = self.service.clone();
        let task = self
            .tokio
            .spawn_blocking(move || service.set_mcp_pairing_ui(&session, &identity, link));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.mcp.pairing_busy = false;
                this.state.status_message = Some(match result {
                    Ok(Ok(())) if link => "已关联旧身份，下次请求起使用其权限和数据。".into(),
                    Ok(Ok(())) => "已解除关联，下次请求起恢复此会话原有的权限和数据。".into(),
                    Ok(Err(error)) => error.message,
                    Err(_) => "保存配对失败，请重试。".into(),
                });
                this.refresh_mcp_state_async(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_mcp_pairing(
        &self,
        idx: usize,
        client: &McpClientAccess,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = &client.grants.client_id;
        let session = id.clone();
        let mut panel = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .text_xs()
            .text_color(rgb(self.theme.accent));
        if let Some(owner) = &client.paired_with {
            let account = owner.clone();
            return panel.child(
                div()
                    .id(("unpair", idx))
                    .role(gpui::Role::Button)
                    .aria_label(format!("解除 {id} 与 {owner} 的关联"))
                    .cursor_pointer()
                    .debug_selector(|| format!("mcp-unpair-{id}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.save_mcp_pairing(session.clone(), account.clone(), false, cx);
                    }))
                    .child(format!("正在使用 {owner} 的身份与权限 · 解除关联")),
            );
        }
        let selecting = self.mcp.pairing.as_ref() == Some(id);
        if !selecting
            && (!self.mcp.grants.iter().any(|row| client.can_pair_with(row))
                || self
                    .mcp
                    .grants
                    .iter()
                    .any(|row| row.paired_with.as_ref() == Some(id)))
        {
            return panel;
        }
        panel = panel.child(
            div()
                .id(("pair", idx))
                .role(gpui::Role::Button)
                .aria_label(if selecting {
                    "取消关联操作"
                } else {
                    "关联已有身份"
                })
                .cursor_pointer()
                .debug_selector(|| format!("mcp-pair-{id}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.mcp.pairing = (!selecting).then(|| session.clone());
                    cx.notify();
                }))
                .child(if selecting {
                    "取消关联操作"
                } else {
                    "关联已有身份…"
                }),
        );
        if selecting {
            panel = panel.child(div().text_color(rgb(self.theme.warning))
                .child(format!("确认下方旧身份后，{id} 将获得其全部权限并可访问其草稿、提醒等数据。请先核对两个 ID。")));
            for (n, candidate) in self
                .mcp
                .grants
                .iter()
                .enumerate()
                .filter(|(_, row)| client.can_pair_with(row))
            {
                let session = id.clone();
                let owner = &candidate.grants.client_id;
                let account = owner.clone();
                panel = panel.child(
                    div()
                        .id(("pair-confirm", n))
                        .role(gpui::Role::Button)
                        .aria_label(format!("确认 {id} 使用旧身份 {owner}"))
                        .cursor_pointer()
                        .debug_selector(|| format!("mcp-confirm-{id}-{owner}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.save_mcp_pairing(session.clone(), account.clone(), true, cx);
                        }))
                        .child(format!("确认使用旧身份 {owner}")),
                );
            }
        }
        panel
    }
}
