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
            self.state.status_message = Some(crate::messages::saving_grants().into());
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
                    Ok(Ok(())) if link => crate::messages::linked().into(),
                    Ok(Ok(())) => crate::messages::unlinked().into(),
                    Ok(Err(error)) => labels::error(&error).into(),
                    Err(_) => crate::messages::pairing_error().into(),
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
                    .aria_label(crate::messages::unlink_ids(id, owner))
                    .cursor_pointer()
                    .debug_selector(|| format!("mcp-unpair-{id}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.save_mcp_pairing(session.clone(), account.clone(), false, cx);
                    }))
                    .child(crate::messages::using_identity(owner)),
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
                    crate::messages::cancel_link()
                } else {
                    crate::messages::link()
                })
                .cursor_pointer()
                .debug_selector(|| format!("mcp-pair-{id}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.mcp.pairing = (!selecting).then(|| session.clone());
                    cx.notify();
                }))
                .child(if selecting {
                    crate::messages::cancel_link()
                } else {
                    crate::messages::link_menu()
                }),
        );
        if selecting {
            panel = panel.child(
                div()
                    .text_color(rgb(self.theme.warning))
                    .child(crate::messages::link_warning(id)),
            );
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
                let (label, text) = if candidate.display_label.is_none() {
                    let warning = crate::messages::confirm_legacy_link(id, owner);
                    (warning.clone(), warning)
                } else {
                    (
                        crate::messages::confirm_link(id, owner),
                        crate::messages::use_existing(owner),
                    )
                };
                panel = panel.child(
                    div()
                        .id(("pair-confirm", n))
                        .role(gpui::Role::Button)
                        .aria_label(label)
                        .cursor_pointer()
                        .debug_selector(|| format!("mcp-confirm-{id}-{owner}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.save_mcp_pairing(session.clone(), account.clone(), true, cx);
                        }))
                        .child(text),
                );
            }
        }
        panel
    }
}
