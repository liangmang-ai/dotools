//! The top input is only a query. Each visible form field owns a GPUI input
//! handler, selection, composition and subscription for the lifetime of its form.
use super::*;

pub(super) struct Field {
    pub(super) input: Entity<SearchInputView>,
    _subscription: Subscription,
}

impl Field {
    // Explorer supplies a whole path, not text to insert at the caret. Only
    // this field consumes it, for the lifetime of the current alias editor.
    fn alias_path(value: &str, cx: &mut Context<LauncherWindow>) -> Self {
        const INDEX: usize = 1;
        let mut field = Self::new(INDEX, crate::messages::alias_path(), "", value, cx);
        let paste = cx.subscribe(
            &field.input,
            |view, source, path: &crate::input::PastedPath, cx| {
                if view
                    .inline_fields
                    .get(INDEX)
                    .is_none_or(|f| f.input != source)
                {
                    return;
                }
                if path.0.chars().any(dotools_protocol::is_unsafe_display_char) {
                    view.state.status_message = Some(crate::messages::alias_invalid().into());
                    cx.notify();
                    return;
                }
                source.update(cx, |input, cx| input.restore_draft(path.0.clone(), cx));
                view.on_field_changed(INDEX, &path.0, cx);
            },
        );
        field._subscription = Subscription::join(field._subscription, paste);
        field
    }

    fn new(
        idx: usize,
        label: &'static str,
        hint: &str,
        value: &str,
        cx: &mut Context<LauncherWindow>,
    ) -> Self {
        let input = cx.new(|cx| {
            let mut input = SearchInputView::new(hint, cx);
            input.selector = format!("inline-input-{idx}");
            input.accessible_role = gpui::Role::TextInput;
            input.accessible_label = label;
            input.buffer.set_text(single_line(value));
            input
        });
        let subscription = cx.subscribe(&input, move |view, source, event: &InputChanged, cx| {
            // InputChanged is asynchronous. Bind the edit to the originating
            // field, even if the user has already moved focus.
            if view
                .inline_fields
                .get(idx)
                .is_some_and(|field| field.input == source)
            {
                view.on_field_changed(idx, &event.0, cx);
            }
        });
        Self {
            input,
            _subscription: subscription,
        }
    }
}

impl LauncherWindow {
    pub(super) fn shows_search_input(&self) -> bool {
        self.pending_removal.is_none()
            && (matches!(
                self.state.view,
                LauncherView::Search | LauncherView::Clipboard
            ) || self.state.view == LauncherView::Shortcuts && self.shortcuts.showing_list())
    }

    pub(super) fn active_input(&self) -> Option<&Entity<SearchInputView>> {
        if self.shows_search_input() {
            return Some(&self.search_input);
        }
        if self.pending_removal.is_some() {
            return None;
        }
        self.inline_fields
            .get(self.field_index())
            .map(|field| &field.input)
    }

    pub(super) fn is_composing(&self, cx: &App) -> bool {
        self.active_input()
            .is_some_and(|input| input.read(cx).is_composing())
    }

    fn field_index(&self) -> usize {
        match self.state.view {
            LauncherView::Settings if self.settings_ui.files.open => self.settings_ui.files.active,
            LauncherView::QuickShortcutForm => self.state.shortcut_form.active_field,
            LauncherView::Shortcuts => self.shortcuts.editor.as_ref().map_or(0, |e| e.active),
            LauncherView::Reminders => self.reminder_page.editor.as_ref().map_or(0, |e| e.active),
            _ => 0,
        }
    }

    pub(super) fn focus_field(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.button_focus = None;
        match self.state.view {
            LauncherView::Settings if self.settings_ui.files.open => {
                self.settings_ui.files.active = idx
            }
            LauncherView::QuickShortcutForm => self.state.shortcut_form.active_field = idx,
            LauncherView::Shortcuts => {
                if let Some(editor) = self.shortcuts.editor.as_mut() {
                    editor.active = idx;
                }
            }
            LauncherView::Reminders => {
                if let Some(editor) = self.reminder_page.editor.as_mut() {
                    editor.active = idx;
                }
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn step_field(&mut self, backward: bool, cx: &mut Context<Self>) {
        if self.inline_fields.len() > 1 {
            let next =
                navigation::next_index(self.field_index(), self.inline_fields.len(), backward);
            self.focus_field(next, cx);
        }
    }

    pub(super) fn on_field_changed(&mut self, idx: usize, value: &str, cx: &mut Context<Self>) {
        self.navigation.clear();
        self.activation_epoch = self.activation_epoch.wrapping_add(1);
        let previous_status = self.state.status_message.take();
        match self.state.view {
            LauncherView::QuickShortcutForm => {
                self.shortcut_draft_changed();
                let form = &mut self.state.shortcut_form;
                value.clone_into([&mut form.name, &mut form.keyword, &mut form.url][idx]);
            }
            LauncherView::Shortcuts => {
                if let Some(editor) = self.shortcuts.editor.as_mut() {
                    value.clone_into(&mut editor.fields[idx].1);
                }
            }
            LauncherView::Reminders => {
                if let Some(editor) = self.reminder_page.editor.as_mut() {
                    editor.update(idx, value);
                    if let Some(field) = editor.error_field {
                        self.state.status_message = if field == idx {
                            editor.check_error()
                        } else {
                            previous_status
                        };
                    }
                } else {
                    self.tab_inputs.insert(self.state.view, value.to_owned());
                }
            }
            LauncherView::Settings if self.settings_ui.files.open => {
                if let Some(draft) = self.settings_ui.files.draft.as_mut() {
                    value.clone_into(if idx == 0 {
                        &mut draft.name
                    } else {
                        &mut draft.path
                    });
                }
            }
            LauncherView::Settings => {
                if let Some(draft) = self.settings_ui.item_keys.draft.as_mut() {
                    value.clone_into(&mut draft.key);
                } else if self.settings_ui.item_keys.open {
                    self.find_key_target(value, cx);
                } else {
                    self.tab_inputs.insert(self.state.view, value.to_owned());
                }
            }
            _ => return,
        }
        cx.notify();
    }

    // Rebuild only on a page/editor transition, never when tabbing between fields.
    pub(super) fn restore_tab_input(&mut self, cx: &mut Context<Self>) {
        self.button_focus = None;
        self.shortcut_focus = keyboard::ButtonRows::default();
        self.inline_fields.clear();
        let draft = self
            .tab_inputs
            .get(&self.state.view)
            .map_or("", String::as_str);
        if self.shows_search_input() {
            self.search_input.update(cx, |input, cx| {
                let (label, hint) = match self.state.view {
                    LauncherView::Clipboard => (
                        crate::messages::filter_clipboard(),
                        crate::messages::filter_clipboard(),
                    ),
                    LauncherView::Shortcuts => (
                        crate::messages::filter_shortcuts(),
                        crate::messages::search_shortcuts(),
                    ),
                    _ => (crate::messages::search(), crate::messages::search_hint()),
                };
                input.accessible_label = label;
                input.placeholder = hint.into();
                input.restore_draft(single_line(draft), cx);
            });
            return;
        }
        let form = &self.state.shortcut_form;
        self.inline_fields = match self.state.view {
            LauncherView::QuickShortcutForm => vec![
                Field::new(
                    0,
                    crate::messages::shortcut_name(),
                    crate::messages::example_name(),
                    &form.name,
                    cx,
                ),
                Field::new(
                    1,
                    crate::messages::trigger_keyword(),
                    crate::messages::example_keyword(),
                    &form.keyword,
                    cx,
                ),
                Field::new(
                    2,
                    crate::messages::target_url(),
                    "https://github.com/liangmang-ai/dotools",
                    &form.url,
                    cx,
                ),
            ],
            LauncherView::Shortcuts if self.shortcuts.editing() => self
                .shortcuts
                .editor
                .iter()
                .flat_map(|e| &e.fields)
                .enumerate()
                .map(|(idx, (label, value))| Field::new(idx, label, "", value, cx))
                .collect(),
            LauncherView::Reminders => match &self.reminder_page.editor {
                Some(editor) => reminder_details::fields()
                    .iter()
                    .zip(&editor.fields)
                    .enumerate()
                    .map(|(idx, (label, value))| Field::new(idx, label, "", value, cx))
                    .collect(),
                None => vec![Field::new(
                    0,
                    crate::messages::reminder_title(),
                    crate::messages::break_title(),
                    draft,
                    cx,
                )],
            },
            LauncherView::Settings
                if self.settings_ui.item_keys.open
                    && self.settings_ui.item_keys.draft.is_none() =>
            {
                vec![Field::new(
                    0,
                    crate::messages::find_key_target(),
                    "",
                    &self.settings_ui.item_keys.query,
                    cx,
                )]
            }
            LauncherView::Settings if self.settings_ui.files.open => {
                match &self.settings_ui.files.draft {
                    Some(draft) => vec![
                        Field::new(0, crate::messages::file_alias(), "", &draft.name, cx),
                        Field::alias_path(&draft.path, cx),
                    ],
                    None => vec![],
                }
            }
            LauncherView::Settings => vec![Field::new(
                0,
                crate::messages::key_input(),
                crate::messages::capture_hint(),
                self.settings_ui
                    .item_keys
                    .draft
                    .as_ref()
                    .map_or(draft, |d| d.key.as_str()),
                cx,
            )],
            _ => Vec::new(),
        };
    }

    pub(super) fn render_field(
        &self,
        id: impl Into<String>,
        idx: usize,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let id = id.into();
        let input = &self.inline_fields[idx].input;
        div()
            .id(id.clone())
            .debug_selector(|| id)
            .flex()
            .flex_shrink_0()
            .items_center()
            .px(px(12.))
            .py(px(if self.state.view == LauncherView::QuickShortcutForm {
                6.
            } else {
                2.
            }))
            .rounded(px(9.))
            .border_1()
            .border_color(rgb(
                if self.button_focus.is_none() && self.field_index() == idx {
                    crate::theme::FOCUS_BORDER
                } else {
                    self.theme.border
                },
            ))
            .bg(rgb(self.theme.field))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    if !this.is_composing(cx) {
                        this.focus_field(idx, cx);
                    }
                    window.focus(&this.focus_handle(cx), cx);
                }),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .when(
                        self.state.view == LauncherView::QuickShortcutForm,
                        |label| label.w(px(110.)).flex_shrink_0(),
                    )
                    .text_color(rgb(self.theme.secondary))
                    .child(input.read(cx).accessible_label),
            )
            .child(input.clone())
    }
}
