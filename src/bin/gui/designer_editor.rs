use super::*;
use remove_1c::designer::model::{FormAttrDef, FormCommandDef, FormDef, FormElementDef};
use remove_1c::designer::query_console::{self, QueryConsoleResult};
use remove_1c::lang::debug::{
    format_trace_entry, format_trace_locals, BreakpointSet, DebugTrace, TraceCursor,
};
use remove_1c::lang::debug_session::{
    format_locals, format_pause_reason, format_stack_frames, SharedDebugSession,
};

/// egui temp-memory key of the open form-editor window state.
const FORM_EDITOR_KEY: &str = "remove1c_form_editor_state_v1";

#[derive(Clone, Copy, PartialEq, Eq)]
enum FormPage {
    General,
    Attributes,
    Commands,
    Elements,
}

/// Draft state of the form-editor window (stored in egui temp memory because
/// the shared `App` struct lives in `gui.rs`).
#[derive(Clone)]
struct FormEditorState {
    object: String,
    /// Name of the form in the model (baseline key).
    orig_name: String,
    /// Form as currently saved in the model.
    baseline: FormDef,
    /// Editable copy shown in the window.
    draft: FormDef,
    page: FormPage,
    error: Option<String>,
    notice: Option<String>,
}

impl FormEditorState {
    fn is_dirty(&self) -> bool {
        let mut normalized = self.draft.clone();
        obj_editor::normalize_form_draft(&mut normalized);
        normalized != self.baseline
    }
}

fn form_element_kind_presets() -> &'static [&'static str] {
    &[
        "field",
        "group",
        "button",
        "table",
        "decoration",
        "label",
        "input",
        "checkbox",
    ]
}

impl App {
    pub(super) fn open_designer_editor(&mut self) {
        let Some(key) = self.designer_props.clone() else {
            return;
        };
        if let Some(rest) = key.strip_prefix("obj:") {
            let name = rest.split(':').next().unwrap_or(rest);
            self.open_object_editor(name, self.editor_tab_for_tree_key(&key));
        }
    }


    /// Open the 1C object-editing child window for a configuration object and
    /// optionally jump to one of its tabs.
    pub(super) fn open_object_editor(&mut self, name: &str, tab: Option<ObjTabId>) -> bool {
        let Some(project) = self.project.as_ref() else {
            return false;
        };
        let Some(info) = obj_editor::object_info(project, name) else {
            return false;
        };
        let tabs = obj_editor::tabs_for(project, &info.name);
        let page = tab
            .and_then(|want| tabs.iter().position(|t| t.id == want))
            .unwrap_or(0);
        self.editor_object = info.name;
        self.editor_open = true;
        self.editor_page = page;
        self.editor_focus = None;
        self.editor_edit.clear();
        self.editor_orig.clear();
        self.editor_scroll = 0.0;
        self.editor_sel = None;
        self.editor_actions_menu = false;
        true
    }


    /// Open the editor from the selected/double-clicked tree row key. Returns
    /// true when the key addressed an object (or a child of one).
    pub(super) fn open_editor_for_key(&mut self, key: &str) -> bool {
        let Some(rest) = key.strip_prefix("obj:") else {
            return false;
        };
        let parts: Vec<&str> = rest.split(':').collect();
        let Some(name) = parts.first().copied() else {
            return false;
        };
        let tab = if parts.len() == 1 {
            Some(ObjTabId::Main)
        } else {
            match parts.get(1).copied() {
                Some("attr") | Some("attrs") | Some("tab") | Some("tabs") => Some(ObjTabId::Data),
                Some("form") | Some("forms") => Some(ObjTabId::Forms),
                Some("module") => Some(ObjTabId::Other),
                _ => None,
            }
        };
        match tab {
            Some(t) => self.open_object_editor(name, Some(t)),
            None => false,
        }
    }

    pub(super) fn editor_tab_for_tree_key(&self, key: &str) -> Option<ObjTabId> {
        let rest = key.strip_prefix("obj:")?;
        let parts: Vec<&str> = rest.split(':').collect();
        if parts.len() == 1 {
            return Some(ObjTabId::Main);
        }
        match parts.get(1).copied() {
            Some("attr") | Some("attrs") | Some("tab") | Some("tabs") => Some(ObjTabId::Data),
            Some("form") | Some("forms") => Some(ObjTabId::Forms),
            Some("module") => Some(ObjTabId::Other),
            _ => None,
        }
    }


    /// Hide the object-editor window (reopened by double-clicking the object).
    pub(super) fn close_object_editor(&mut self) {
        self.editor_open = false;
        self.editor_focus = None;
        self.editor_edit.clear();
        self.editor_orig.clear();
        self.editor_sel_anchor = None;
        self.editor_scroll_x = 0.0;
        self.editor_scroll = 0.0;
        self.editor_sel = None;
        self.editor_actions_menu = false;
        self.editor_drag = None;
        self.editor_resize = None;
    }


    /// Start editing an object-editor field with its current value.
    pub(super) fn start_editor_focus(&mut self, focus: EditorFocus, value: String) {
        let len = value.chars().count();
        self.editor_edit = value.clone();
        self.editor_orig = value;
        self.editor_focus = Some(focus);
        self.editor_caret = len;
        self.editor_sel_anchor = if len > 0 { Some(0) } else { None };
        self.editor_scroll_x = 0.0;
    }


    /// Commit the focused object-editor field into the project model. Returns
    /// false (keeping focus and buffer) when the model rejects the value.
    pub(super) fn commit_editor_focus(&mut self, now: f64) -> bool {
        let Some(focus) = self.editor_focus.clone() else {
            return true;
        };
        if self.editor_edit == self.editor_orig {
            self.editor_focus = None;
            self.editor_edit.clear();
            self.editor_orig.clear();
            self.editor_sel_anchor = None;
            self.editor_scroll_x = 0.0;
            return true;
        }
        let object = self.editor_object.clone();
        let text = self.editor_edit.clone();
        let before = self.project.as_ref().map(|p| p.model.clone());
        let result = match (&focus, self.project.as_mut()) {
            (EditorFocus::Main(key), Some(project)) => {
                obj_editor::set_main_field_by_key(project, &object, key, &text)
            }
            (EditorFocus::Tab { tab, field }, Some(project)) => {
                obj_editor::set_tab_field(project, &object, *tab, field, &text)
            }
            (_, None) => Err("Нет открытого проекта".to_string()),
        };
        match result {
            Ok(()) => {
                if let EditorFocus::Main(key) = &focus {
                    if key == "name" {
                        self.editor_object = text.trim().to_string();
                        self.designer_sel = format!("obj:{}", self.editor_object);
                    }
                }
                self.record_undo_snapshot(before);
                self.refresh_project_view();
                self.editor_focus = None;
                self.editor_edit.clear();
                self.editor_orig.clear();
                self.editor_sel_anchor = None;
                self.editor_scroll_x = 0.0;
                self.tree_cache_sig = 0;
                self.notify("Изменения применены", now);
                true
            }
            Err(e) => {
                self.notify(e, now);
                false
            }
        }
    }

    pub(super) fn editor_transition(&mut self, tab: ObjTabId) {
        let page = self
            .project
            .as_ref()
            .and_then(|p| obj_editor::tabs_for(p, &self.editor_object).iter().position(|t| t.id == tab))
            .unwrap_or(0);
        if page != self.editor_page {
            self.editor_page = page;
            self.editor_scroll = 0.0;
            self.editor_sel = None;
        }
    }


    /// «Действия» menu of the object-editor window: delete the edited object.
    pub(super) fn run_editor_menu_item(&mut self, item: EditorMenuItem, now: f64) {
        self.editor_actions_menu = false;
        match item {
            EditorMenuItem::OpenModule => {
                self.editor_actions_menu = false;
                if self.try_commit_focus(now) {
                    self.open_module_editor_for(&self.editor_object.clone());
                }
            }
            EditorMenuItem::CloseWindow => {
                if self.try_commit_focus(now) {
                    self.close_object_editor();
                }
            }
            EditorMenuItem::DeleteObject => {
                if !self.try_commit_focus(now) {
                    return;
                }
                self.designer_sel = format!("obj:{}", self.editor_object);
                self.request_delete_designer_object(now);
            }
        }
    }


    /// Open the module editor window for `object` (catalog/document module or
    /// the module inside a decoded preserved metadata snapshot).
    pub(super) fn open_module_editor_for(&mut self, object: &str) {
        let Some(project) = self.project.as_ref() else {
            return;
        };
        let Some(source) = object_module_source(project, object) else {
            return;
        };
        let title = obj_editor::object_info(project, object)
            .map(|i| i.window_title)
            .unwrap_or_else(|| object.to_string());
        self.module_object = object.to_string();
        self.module_title = title;
        self.module_buf = source.clone();
        self.module_orig = source;
        self.module_error = None;
        self.module_window_open = true;
    }


    /// Apply the module text from the module editor window.
    pub(super) fn apply_module(&mut self, now: f64) {
        if self.module_buf == self.module_orig {
            self.module_error = None;
            self.notify("Модуль не изменён", now);
            return;
        }
        let object = self.module_object.clone();
        let text = self.module_buf.clone();
        if self.project.is_none() {
            self.module_error = Some("Нет открытого проекта".to_string());
            return;
        }
        let before = self.project.as_ref().map(|p| p.model.clone());
        let result = set_object_module_source(self.project.as_mut().unwrap(), &object, &text);
        match result {
            Ok(()) => {
                self.record_undo_snapshot(before);
                self.module_orig = text;
                self.module_error = None;
                self.refresh_project_view();
                self.tree_cache_sig = 0;
                self.notify("Модуль объекта применён", now);
            }
            Err(e) => {
                self.module_error = Some(e.clone());
                self.notify(format!("Не удалось применить модуль: {}", e), now);
            }
        }
    }


    // ---- form editor window ------------------------------------------------

    /// Open the form editor window on a model form of a catalog/document.
    pub(super) fn open_form_editor(&mut self, ctx: &egui::Context, object: &str, form: &str) {
        let Some(project) = self.project.as_ref() else {
            return;
        };
        let Some(draft) = obj_editor::form_draft(project, object, form) else {
            return;
        };
        let object_name = obj_editor::object_info(project, object)
            .map(|info| info.name)
            .unwrap_or_else(|| object.to_string());
        let state = FormEditorState {
            object: object_name,
            orig_name: form.to_string(),
            baseline: draft.clone(),
            draft,
            page: FormPage::General,
            error: None,
            notice: None,
        };
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique(FORM_EDITOR_KEY), state);
        });
    }

    fn load_form_editor_draft(&mut self, state: &mut FormEditorState, form: &str) {
        let Some(project) = self.project.as_ref() else {
            return;
        };
        let Some(draft) = obj_editor::form_draft(project, &state.object, form) else {
            return;
        };
        state.orig_name = form.to_string();
        state.baseline = draft.clone();
        state.draft = draft;
        state.error = None;
    }

    fn apply_form_editor_draft(&mut self, state: &mut FormEditorState, now: f64) {
        let Some(project) = self.project.as_ref() else {
            return;
        };
        let before = project.model.clone();
        let mut normalized = state.draft.clone();
        obj_editor::normalize_form_draft(&mut normalized);
        let result = {
            let Some(project) = self.project.as_mut() else {
                return;
            };
            obj_editor::apply_form_draft(project, &state.object, &state.orig_name, &normalized)
        };
        match result {
            Ok(warnings) => {
                state.draft = normalized.clone();
                state.orig_name = normalized.name.clone();
                state.baseline = normalized;
                state.error = None;
                let message = if warnings.is_empty() {
                    "Форма применена".to_string()
                } else {
                    format!("Форма применена; предупреждения: {}", warnings.join("; "))
                };
                state.notice = Some(message.clone());
                self.record_undo_snapshot(Some(before));
                self.refresh_project_view();
                self.tree_cache_sig = 0;
                self.editor_sel = None;
                self.notify(message, now);
            }
            Err(error) => {
                state.error = Some(error.clone());
                self.notify(format!("Не удалось применить форму: {}", error), now);
            }
        }
    }

    fn form_editor_add_form(&mut self, state: &mut FormEditorState, now: f64) {
        let taken = self
            .project
            .as_ref()
            .map(|project| obj_editor::form_list(project, &state.object))
            .unwrap_or_default();
        let name = unique_name("Форма", &taken);
        let before = self.project.as_ref().map(|project| project.model.clone());
        let result = match self.project.as_mut() {
            Some(project) => {
                obj_editor::add_form(project, &state.object, &name, &name, DFormKind::Item)
            }
            None => Err("Нет открытого проекта".to_string()),
        };
        match result {
            Ok(()) => {
                self.record_undo_snapshot(before);
                self.refresh_project_view();
                self.tree_cache_sig = 0;
                self.editor_sel = None;
                self.load_form_editor_draft(state, &name);
                state.notice = Some(format!("Создана форма «{}»", name));
                self.notify("Форма добавлена", now);
            }
            Err(error) => {
                state.error = Some(error.clone());
                self.notify(error, now);
            }
        }
    }

    /// Delete the form open in the editor. Returns false when no forms remain
    /// and the editor window should close.
    fn form_editor_delete_form(&mut self, state: &mut FormEditorState, now: f64) -> bool {
        let deleted = state.orig_name.clone();
        let before = self.project.as_ref().map(|project| project.model.clone());
        let result = match self.project.as_mut() {
            Some(project) => {
                // Delete the model form, not the unsaved renamed draft name.
                obj_editor::remove_form(project, &state.object, &deleted)
            }
            None => Err("Нет открытого проекта".to_string()),
        };
        match result {
            Ok(()) => {
                self.record_undo_snapshot(before);
                self.refresh_project_view();
                self.tree_cache_sig = 0;
                self.editor_sel = None;
                let remaining = self
                    .project
                    .as_ref()
                    .map(|project| obj_editor::form_list(project, &state.object))
                    .unwrap_or_default();
                if let Some(next) = remaining.first() {
                    self.load_form_editor_draft(state, next);
                    state.notice = Some(format!("Форма «{}» удалена", deleted));
                }
                self.notify(format!("Форма «{}» удалена", deleted), now);
                !remaining.is_empty()
            }
            Err(error) => {
                state.error = Some(error.clone());
                self.notify(error, now);
                true
            }
        }
    }

    /// Dedicated form editor window: select/create/delete forms and edit name,
    /// synonym, kind, module, form attributes, commands and elements.
    pub(super) fn draw_form_editor_window(&mut self, ctx: &egui::Context, now: f64) {
        let Some(mut state) =
            ctx.data(|d| d.get_temp::<FormEditorState>(egui::Id::unique(FORM_EDITOR_KEY)))
        else {
            return;
        };
        let Some(project) = self.project.as_ref() else {
            ctx.data_mut(|d| d.remove::<FormEditorState>(egui::Id::unique(FORM_EDITOR_KEY)));
            return;
        };
        if obj_editor::form_draft(project, &state.object, &state.orig_name).is_none() {
            // The form was deleted or undone away underneath the window.
            ctx.data_mut(|d| d.remove::<FormEditorState>(egui::Id::unique(FORM_EDITOR_KEY)));
            return;
        }
        let forms = obj_editor::form_list(project, &state.object);
        let object_title = obj_editor::object_info(project, &state.object)
            .map(|info| info.window_title)
            .unwrap_or_else(|| state.object.clone());

        let mut open = true;
        let mut switch_to: Option<String> = None;
        let mut new_clicked = false;
        let mut delete_clicked = false;
        let mut apply_clicked = false;
        let mut close_clicked = false;

        egui::Window::new(format!("Редактор формы — {}", object_title))
            .id(egui::Id::unique("remove1c_form_editor"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([900.0, 660.0])
            .min_size([560.0, 340.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Форма:");
                    egui::ComboBox::from_id_salt("form_editor_pick")
                        .selected_text(state.orig_name.clone())
                        .width(220.0)
                        .show_ui(ui, |ui| {
                            for form in &forms {
                                if ui
                                    .selectable_label(form == &state.orig_name, form)
                                    .clicked()
                                    && form != &state.orig_name
                                {
                                    switch_to = Some(form.clone());
                                }
                            }
                        });
                    if ui.button("Новая").clicked() {
                        new_clicked = true;
                    }
                    if ui.button("Удалить").clicked() {
                        delete_clicked = true;
                    }
                    if ui.button("Применить").clicked() {
                        apply_clicked = true;
                    }
                    if ui.button("Закрыть").clicked() {
                        close_clicked = true;
                    }
                    if state.is_dirty() {
                        ui.label(
                            egui::RichText::new("Есть неприменённые изменения")
                                .color(egui::Color32::from_rgb(0x9A, 0x5A, 0x00)),
                        );
                    } else {
                        ui.label(egui::RichText::new("Изменений нет").weak());
                    }
                });
                if let Some(error) = &state.error {
                    ui.label(
                        egui::RichText::new(format!("Ошибка: {}", error))
                            .color(egui::Color32::from_rgb(0xA6, 0x2A, 0x00)),
                    );
                }
                if let Some(notice) = &state.notice {
                    ui.label(
                        egui::RichText::new(notice).color(egui::Color32::from_rgb(0x20, 0x50, 0x90)),
                    );
                }
                ui.separator();
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut state.page, FormPage::General, "Форма");
                    ui.selectable_value(&mut state.page, FormPage::Attributes, "Реквизиты формы");
                    ui.selectable_value(&mut state.page, FormPage::Commands, "Команды формы");
                    ui.selectable_value(&mut state.page, FormPage::Elements, "Элементы формы");
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match state.page {
                        FormPage::General => {
                            egui::Grid::new("form_editor_general")
                                .num_columns(2)
                                .spacing([10.0, 6.0])
                                .show(ui, |ui| {
                                    ui.label("Имя:");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut state.draft.name)
                                            .desired_width(300.0),
                                    );
                                    ui.end_row();
                                    ui.label("Синоним:");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut state.draft.synonym)
                                            .desired_width(300.0),
                                    );
                                    ui.end_row();
                                    ui.label("Вид:");
                                    egui::ComboBox::from_id_salt("form_editor_kind")
                                        .selected_text(obj_editor::form_kind_label(
                                            &state.draft.kind,
                                        ))
                                        .width(220.0)
                                        .show_ui(ui, |ui| {
                                            if ui
                                                .selectable_label(
                                                    matches!(state.draft.kind, DFormKind::Item),
                                                    "Форма элемента",
                                                )
                                                .clicked()
                                            {
                                                state.draft.kind = DFormKind::Item;
                                            }
                                            if ui
                                                .selectable_label(
                                                    matches!(state.draft.kind, DFormKind::List),
                                                    "Форма списка",
                                                )
                                                .clicked()
                                            {
                                                state.draft.kind = DFormKind::List;
                                            }
                                            if ui
                                                .selectable_label(
                                                    matches!(state.draft.kind, DFormKind::Choice),
                                                    "Форма выбора",
                                                )
                                                .clicked()
                                            {
                                                state.draft.kind = DFormKind::Choice;
                                            }
                                            let is_other =
                                                matches!(state.draft.kind, DFormKind::Other(_));
                                            if ui
                                                .selectable_label(is_other, "Другая")
                                                .clicked()
                                                && !is_other
                                            {
                                                state.draft.kind =
                                                    DFormKind::Other(String::new());
                                            }
                                        });
                                    ui.end_row();
                                });
                            if let DFormKind::Other(name) = &mut state.draft.kind {
                                ui.horizontal(|ui| {
                                    ui.label("Название вида:");
                                    ui.add(
                                        egui::TextEdit::singleline(name).desired_width(220.0),
                                    );
                                });
                            }
                            ui.add_space(6.0);
                            ui.label("Модуль формы:");
                            ui.add(
                                egui::TextEdit::multiline(&mut state.draft.module)
                                    .code_editor()
                                    .lock_focus(true)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(14)
                                    .hint_text("// Модуль формы"),
                            );
                        }
                        FormPage::Attributes => {
                            if ui.button("Добавить реквизит").clicked() {
                                let taken: Vec<String> = state
                                    .draft
                                    .attributes
                                    .iter()
                                    .map(|a| a.name.clone())
                                    .collect();
                                let name = unique_name("РеквизитФормы", &taken);
                                state
                                    .draft
                                    .attributes
                                    .push(FormAttrDef::new(&name, &name));
                            }
                            ui.separator();
                            if state.draft.attributes.is_empty() {
                                ui.label(egui::RichText::new("Реквизитов формы нет").weak());
                            }
                            let mut remove: Option<usize> = None;
                            for index in 0..state.draft.attributes.len() {
                                ui.push_id(("form_attr_row", index), |ui| {
                                    ui.horizontal(|ui| {
                                        let attribute = &mut state.draft.attributes[index];
                                        ui.add(
                                            egui::TextEdit::singleline(&mut attribute.name)
                                                .desired_width(140.0)
                                                .hint_text("Имя"),
                                        );
                                        ui.add(
                                            egui::TextEdit::singleline(&mut attribute.title)
                                                .desired_width(150.0)
                                                .hint_text("Заголовок"),
                                        );
                                        let mut hint =
                                            attribute.ty_hint.clone().unwrap_or_default();
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(&mut hint)
                                                    .desired_width(110.0)
                                                    .hint_text("Тип"),
                                            )
                                            .changed()
                                        {
                                            attribute.ty_hint = if hint.trim().is_empty() {
                                                None
                                            } else {
                                                Some(hint)
                                            };
                                        }
                                        ui.checkbox(&mut attribute.main, "Основной");
                                        if ui.button("Удалить").clicked() {
                                            remove = Some(index);
                                        }
                                    });
                                });
                            }
                            if let Some(index) = remove {
                                if index < state.draft.attributes.len() {
                                    state.draft.attributes.remove(index);
                                }
                            }
                        }
                        FormPage::Commands => {
                            if ui.button("Добавить команду").clicked() {
                                let taken: Vec<String> = state
                                    .draft
                                    .commands
                                    .iter()
                                    .map(|c| c.name.clone())
                                    .collect();
                                let name = unique_name("КомандаФормы", &taken);
                                state
                                    .draft
                                    .commands
                                    .push(FormCommandDef::new(&name, &name));
                            }
                            ui.separator();
                            if state.draft.commands.is_empty() {
                                ui.label(egui::RichText::new("Команд формы нет").weak());
                            }
                            let mut remove: Option<usize> = None;
                            for index in 0..state.draft.commands.len() {
                                ui.push_id(("form_cmd_row", index), |ui| {
                                    ui.horizontal(|ui| {
                                        let command = &mut state.draft.commands[index];
                                        ui.add(
                                            egui::TextEdit::singleline(&mut command.name)
                                                .desired_width(140.0)
                                                .hint_text("Имя"),
                                        );
                                        ui.add(
                                            egui::TextEdit::singleline(&mut command.title)
                                                .desired_width(170.0)
                                                .hint_text("Заголовок"),
                                        );
                                        let mut action =
                                            command.action.clone().unwrap_or_default();
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(&mut action)
                                                    .desired_width(170.0)
                                                    .hint_text("Обработчик"),
                                            )
                                            .changed()
                                        {
                                            command.action = if action.trim().is_empty() {
                                                None
                                            } else {
                                                Some(action)
                                            };
                                        }
                                        if ui.button("Удалить").clicked() {
                                            remove = Some(index);
                                        }
                                    });
                                });
                            }
                            if let Some(index) = remove {
                                if index < state.draft.commands.len() {
                                    state.draft.commands.remove(index);
                                }
                            }
                        }
                        FormPage::Elements => {
                            if ui.button("Добавить элемент").clicked() {
                                let taken: Vec<String> = state
                                    .draft
                                    .elements
                                    .iter()
                                    .map(|e| e.name.clone())
                                    .collect();
                                let name = unique_name("Элемент", &taken);
                                state
                                    .draft
                                    .elements
                                    .push(FormElementDef::new(name, "field"));
                            }
                            ui.separator();
                            if state.draft.elements.is_empty() {
                                ui.label(egui::RichText::new("Элементов формы нет").weak());
                            }
                            let mut remove: Option<usize> = None;
                            for index in 0..state.draft.elements.len() {
                                ui.push_id(("form_el_row", index), |ui| {
                                    ui.horizontal(|ui| {
                                        let element = &mut state.draft.elements[index];
                                        ui.add(
                                            egui::TextEdit::singleline(&mut element.name)
                                                .desired_width(130.0)
                                                .hint_text("Имя"),
                                        );
                                        let current = if element.kind.trim().is_empty() {
                                            "(вид)".to_string()
                                        } else {
                                            element.kind.clone()
                                        };
                                        egui::ComboBox::from_id_salt(("form_el_kind", index))
                                            .selected_text(current)
                                            .width(110.0)
                                            .show_ui(ui, |ui| {
                                                for preset in form_element_kind_presets() {
                                                    if ui
                                                        .selectable_label(
                                                            element.kind == *preset,
                                                            *preset,
                                                        )
                                                        .clicked()
                                                    {
                                                        element.kind = (*preset).to_string();
                                                    }
                                                }
                                                if !element.kind.trim().is_empty()
                                                    && !form_element_kind_presets()
                                                        .contains(&element.kind.as_str())
                                                {
                                                    let _ = ui.selectable_label(
                                                        true,
                                                        element.kind.clone(),
                                                    );
                                                }
                                            });
                                        let mut data_path =
                                            element.data_path.clone().unwrap_or_default();
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(&mut data_path)
                                                    .desired_width(130.0)
                                                    .hint_text("Путь данных"),
                                            )
                                            .changed()
                                        {
                                            element.data_path = if data_path.trim().is_empty() {
                                                None
                                            } else {
                                                Some(data_path)
                                            };
                                        }
                                        let mut title =
                                            element.title.clone().unwrap_or_default();
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(&mut title)
                                                    .desired_width(120.0)
                                                    .hint_text("Заголовок"),
                                            )
                                            .changed()
                                        {
                                            element.title = if title.trim().is_empty() {
                                                None
                                            } else {
                                                Some(title)
                                            };
                                        }
                                        if ui.button("Удалить").clicked() {
                                            remove = Some(index);
                                        }
                                    });
                                });
                            }
                            if let Some(index) = remove {
                                if index < state.draft.elements.len() {
                                    state.draft.elements.remove(index);
                                }
                            }
                        }
                    });
                ui.separator();
                let issues = obj_editor::check_form_draft(
                    project,
                    &state.object,
                    &state.orig_name,
                    &state.draft,
                );
                if issues.is_empty() {
                    ui.label(
                        egui::RichText::new("Проверка формы: замечаний нет")
                            .color(egui::Color32::from_rgb(0x2E, 0x6B, 0x2E)),
                    );
                } else {
                    for issue in issues {
                        ui.label(
                            egui::RichText::new(format!("Проверка: {}", issue))
                                .color(egui::Color32::from_rgb(0xA6, 0x2A, 0x00)),
                        );
                    }
                }
                ui.label(
                    egui::RichText::new(
                        "Применение: в CONFIG записываются имя, синоним, вид и модуль формы. \
                         Реквизиты, команды и элементы формы сохраняются в модель и project.txt, \
                         но в CONFIG не переносятся — при применении будет показано предупреждение.",
                    )
                    .weak(),
                );
            });

        let dirty = state.is_dirty();
        let mut keep_state = true;

        if !open || close_clicked {
            if dirty {
                self.notify("Форма закрыта без применения изменений", now);
            }
            keep_state = false;
        } else {
            if apply_clicked {
                if dirty {
                    self.apply_form_editor_draft(&mut state, now);
                } else {
                    state.notice = Some("Изменений нет".to_string());
                }
            }
            if new_clicked {
                self.form_editor_add_form(&mut state, now);
            }
            if delete_clicked {
                keep_state = self.form_editor_delete_form(&mut state, now);
            }
            if keep_state {
                if let Some(target) = switch_to {
                    let warning = if state.is_dirty() {
                        "Неприменённые изменения формы отменены".to_string()
                    } else {
                        String::new()
                    };
                    self.load_form_editor_draft(&mut state, &target);
                    if !warning.is_empty() {
                        state.notice = Some(warning);
                    }
                }
            }
        }

        if keep_state {
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::unique(FORM_EDITOR_KEY), state);
            });
        } else {
            ctx.data_mut(|d| d.remove::<FormEditorState>(egui::Id::unique(FORM_EDITOR_KEY)));
        }
    }

    /// Floating module editor window (light 1C visuals, real multiline text
    /// editor with caret, selection, clipboard and undo built into egui).
    pub(super) fn draw_module_window(&mut self, ctx: &egui::Context, now: f64) {
        self.draw_form_editor_window(ctx, now);
        if !self.module_window_open {
            return;
        }
        let title = format!("Модуль объекта — {}", self.module_title);
        let mut open = true;
        let mut apply_clicked = false;
        let mut close_clicked = false;
        let mut debug_clicked = false;
        let mut console_clicked = false;
        let dirty = self.module_buf != self.module_orig;
        egui::Window::new(title)
            .id(egui::Id::new("remove1c_module_editor"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([780.0, 560.0])
            .min_size([420.0, 240.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Применить").clicked() {
                        apply_clicked = true;
                    }
                    if ui.button("Закрыть").clicked() {
                        close_clicked = true;
                    }
                    if ui.button("Отладчик").on_hover_text(
                        "Открыть панель отладки с текстом этого модуля (F3)",
                    ).clicked() {
                        debug_clicked = true;
                    }
                    if ui.button("Консоль запросов").on_hover_text(
                        "Открыть консоль запросов к базе проекта (F6)",
                    ).clicked() {
                        console_clicked = true;
                    }
                    if dirty {
                        ui.label(egui::RichText::new("Есть неприменённые изменения").color(egui::Color32::from_rgb(0x9A, 0x5A, 0x00)));
                    } else {
                        ui.label(egui::RichText::new("Изменений нет").weak());
                    }
                    ui.label(egui::RichText::new("Ctrl+S — применить").weak());
                });
                if let Some(err) = &self.module_error {
                    ui.label(egui::RichText::new(format!("Ошибка: {}", err)).color(egui::Color32::from_rgb(0xA6, 0x2A, 0x00)));
                }
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut self.module_buf)
                                .code_editor()
                                .lock_focus(true)
                                .desired_width(f32::INFINITY)
                                .desired_rows(26)
                                .hint_text("// Модуль объекта"),
                        );
                    });
            });
        if !Self::devtools_text_focused(ctx)
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S))
        {
            apply_clicked = true;
        }
        if apply_clicked {
            self.apply_module(now);
        }
        if debug_clicked {
            let source = self.module_buf.clone();
            let object = self.module_title.clone();
            self.open_designer_debugger_with(ctx, source, object);
            self.notify("Отладчик открыт для модуля", now);
        }
        if console_clicked {
            Self::set_query_console_open(ctx, true);
        }
        if close_clicked {
            open = false;
        }
        if !open {
            let unsaved = self.module_buf != self.module_orig;
            self.module_window_open = false;
            self.module_error = None;
            if unsaved {
                self.notify("Модуль закрыт без применения изменений", now);
            }
        }
    }

    pub(super) fn run_editor_add(&mut self, action: EditorAddAction, now: f64) {
        let object = self.editor_object.clone();
        if self.project.is_none() {
            self.notify("Нет открытого проекта", now);
            return;
        }
        let before = self.project.as_ref().map(|p| p.model.clone());
        let result = {
            let project = self.project.as_mut().unwrap();
            match action {
                EditorAddAction::Attribute => {
                    let taken = editor_section_names(project, &object, ObjTabId::Data, "Реквизиты");
                    let name = unique_name("Реквизит", &taken);
                    obj_editor::add_attribute(
                        project,
                        &object,
                        AttrDef::new(&name, &name, DType::String),
                    )
                }
                EditorAddAction::TabularSection => {
                    let taken =
                        editor_section_names(project, &object, ObjTabId::Data, "Табличные части");
                    let name = unique_name("ТабличнаяЧасть", &taken);
                    obj_editor::add_tabular_section(
                        project,
                        &object,
                        TabularDef::new(&name, &name),
                    )
                }
                EditorAddAction::TabularAttribute(section) => {
                    let title = format!("Реквизиты табличной части «{}»", section);
                    let taken = editor_section_names(project, &object, ObjTabId::Data, &title);
                    let name = unique_name("Реквизит", &taken);
                    obj_editor::add_tabular_attribute(
                        project,
                        &object,
                        &section,
                        AttrDef::new(&name, &name, DType::String),
                    )
                }
                EditorAddAction::Form => {
                    let taken = editor_section_names(project, &object, ObjTabId::Forms, "Формы");
                    let name = unique_name("Форма", &taken);
                    obj_editor::add_form(project, &object, &name, &name, DFormKind::Item)
                }
                EditorAddAction::Dimension => {
                    let taken =
                        editor_section_names(project, &object, ObjTabId::Data, "Измерения");
                    let name = unique_name("Измерение", &taken);
                    obj_editor::add_dimension(
                        project,
                        &object,
                        AttrDef::new(&name, &name, DType::String),
                    )
                }
                EditorAddAction::Resource => {
                    let taken = editor_section_names(project, &object, ObjTabId::Data, "Ресурсы");
                    let name = unique_name("Ресурс", &taken);
                    obj_editor::add_resource(
                        project,
                        &object,
                        AttrDef::new(&name, &name, DType::String),
                    )
                }
            }
        };
        match result {
            Ok(()) => {
                self.record_undo_snapshot(before);
                self.refresh_project_view();
                self.tree_cache_sig = 0;
                self.editor_sel = None;
                self.notify("Добавлено", now);
            }
            Err(e) => self.notify(e, now),
        }
    }

    pub(super) fn run_editor_remove(&mut self, action: EditorRemoveAction, now: f64) {
        let object = self.editor_object.clone();
        if self.project.is_none() {
            self.notify("Нет открытого проекта", now);
            return;
        }
        let before = self.project.as_ref().map(|p| p.model.clone());
        let result = {
            let project = self.project.as_mut().unwrap();
            match action {
                EditorRemoveAction::Attribute(name) => {
                    obj_editor::remove_attribute(project, &object, &name)
                }
                EditorRemoveAction::TabularSection(name) => {
                    obj_editor::remove_tabular_section(project, &object, &name)
                }
                EditorRemoveAction::TabularAttribute(section, name) => {
                    obj_editor::remove_tabular_attribute(project, &object, &section, &name)
                }
                EditorRemoveAction::Form(name) => obj_editor::remove_form(project, &object, &name),
                EditorRemoveAction::Dimension(name) => {
                    obj_editor::remove_dimension(project, &object, &name)
                }
                EditorRemoveAction::Resource(name) => {
                    obj_editor::remove_resource(project, &object, &name)
                }
            }
        };
        match result {
            Ok(()) => {
                self.record_undo_snapshot(before);
                self.refresh_project_view();
                self.tree_cache_sig = 0;
                self.editor_sel = None;
                self.editor_actions_menu = false;
                self.notify("Удалено", now);
            }
            Err(e) => self.notify(e, now),
        }
    }

    // ---- project management ------------------------------------------------
    // Slice 1 wiring: the project mirrors the session configuration on entry;
    // opening/creating a project replaces the session configuration so the
    // read-only designer tree shows the project content. Editing is not wired
    // to the model yet, so only "Создать проект" (never saved) sets the dirty
    // flag, and saving clears it.
}

// ---------------------------------------------------------------------------
// Configurator developer tools: query console (F6) and module debugger (F3)
// ---------------------------------------------------------------------------
//
// Both panels are egui windows whose state lives in egui temp memory (the
// shared `App` struct is defined in `gui.rs` and is not extended here). They
// are painted from `draw_designer` every frame in configurator mode.
//
// Observed vs modeled:
// * the query console executes the real 1C query engine (`query::execute`)
//   against a real in-memory `core::Db`: either the loaded session base, the
//   project model applied via `apply_config`, or the base with the model
//   merged on top (see `designer::query_console`);
// * the debugger drives the real threaded `lang::debug_session::DebugSession`
//   (real interpreter statements, breakpoints, stepping, call stack and
//   locals); «Трассировка» runs the real `lang::trace_module` and lets the
//   user step through the recorded `DebugTrace` with `TraceCursor`;
// * modeled limitation: a debugged module runs in an isolated `Interp` with
//   no project database/context, so `Справочники`/query calls to the project
//   base are not available there (the query console is for base queries).

const QUERY_CONSOLE_KEY: &str = "remove1c_designer_query_console_state_v1";
const QUERY_EDITOR_ID: &str = "remove1c_query_console_editor";
const QUERY_PARAMS_ID: &str = "remove1c_query_console_params";
const DESIGNER_DEBUG_KEY: &str = "remove1c_designer_debug_state_v1";
const DEBUG_SOURCE_ID: &str = "remove1c_designer_debug_source";
const DEBUG_BREAKPOINTS_ID: &str = "remove1c_designer_debug_breakpoints";

#[derive(Clone)]
struct QueryConsoleState {
    open: bool,
    query: String,
    params_text: String,
    source: query_console::QueryDbMode,
    result: Option<QueryConsoleResult>,
    status: String,
    elapsed_ms: Option<u128>,
    last_rect: egui::Rect,
}

impl Default for QueryConsoleState {
    fn default() -> Self {
        QueryConsoleState {
            open: false,
            query: "ВЫБРАТЬ\n\tНоменклатура.Код КАК Код,\n\tНоменклатура.Наименование КАК Наименование\nИЗ\n\tСправочник.Номенклатура КАК Номенклатура\nУПОРЯДОЧИТЬ ПО\n\tНоменклатура.Код".to_string(),
            params_text: String::new(),
            source: query_console::QueryDbMode::default(),
            result: None,
            status: "Введите запрос 1С и нажмите «Выполнить» (Ctrl+Enter)".to_string(),
            elapsed_ms: None,
            last_rect: egui::Rect::NOTHING,
        }
    }
}

#[derive(Clone)]
struct DebugStepRecord {
    title: String,
    summary: String,
    stack: Vec<String>,
    locals: Vec<(String, String)>,
}

#[derive(Clone)]
struct DesignerDebuggerState {
    open: bool,
    object: String,
    source: String,
    breakpoints_text: String,
    session: Option<SharedDebugSession>,
    paused: bool,
    status: String,
    pause_reason: String,
    current_line: Option<usize>,
    stack: Vec<String>,
    locals: Vec<(String, String)>,
    history: Vec<DebugStepRecord>,
    selected_step: Option<usize>,
    trace: Option<DebugTrace>,
    trace_cursor: TraceCursor,
    trace_error: Option<String>,
    output: Vec<String>,
    result_text: String,
    last_rect: egui::Rect,
}

impl Default for DesignerDebuggerState {
    fn default() -> Self {
        DesignerDebuggerState {
            open: false,
            object: String::new(),
            source: "Перем А;\nА = 1;\nА = А + 1;\nСообщить(А);".to_string(),
            breakpoints_text: String::new(),
            session: None,
            paused: false,
            status: "Не запущен".to_string(),
            pause_reason: String::new(),
            current_line: None,
            stack: Vec::new(),
            locals: Vec::new(),
            history: Vec::new(),
            selected_step: None,
            trace: None,
            trace_cursor: TraceCursor::new(),
            trace_error: None,
            output: Vec::new(),
            result_text: String::new(),
            last_rect: egui::Rect::NOTHING,
        }
    }
}

impl DesignerDebuggerState {
    fn is_active(&self) -> bool {
        self.session.is_some()
    }

    fn apply_debug_event(&mut self, event: DebugEvent) {
        match event {
            DebugEvent::Paused { pause, locals } => {
                self.paused = true;
                self.current_line = Some(pause.position.line);
                self.pause_reason = format_pause_reason(&pause.reason);
                self.stack = format_stack_frames(&pause.stack);
                self.locals = format_locals(&locals);
                self.status = format!(
                    "Пауза: строка {} ({})",
                    pause.position.line, self.pause_reason
                );
                let stack_line = pause
                    .stack
                    .iter()
                    .map(|frame| {
                        format!(
                            "{}:{}",
                            remove_1c::lang::debug::trace_routine_label(frame.routine.as_deref()),
                            frame.line
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" > ");
                let summary = format!(
                    "строка {} — {} — стек: {}",
                    pause.position.line, self.pause_reason, stack_line
                );
                self.history.push(DebugStepRecord {
                    title: format!("Шаг {}", self.history.len() + 1),
                    summary,
                    stack: self.stack.clone(),
                    locals: self.locals.clone(),
                });
                self.selected_step = Some(self.history.len() - 1);
            }
            DebugEvent::Finished(result) => {
                self.paused = false;
                self.session = None;
                match result {
                    Ok(run) => {
                        self.status = "Завершено".to_string();
                        self.output = run.output.clone();
                        let mut globals: Vec<String> = run
                            .globals
                            .iter()
                            .map(|(name, value)| {
                                format!("{} = {}", name, value.to_1c_string())
                            })
                            .collect();
                        globals.sort();
                        self.result_text = format!(
                            "Переменные модуля: {}",
                            if globals.is_empty() {
                                "—".to_string()
                            } else {
                                globals.join("; ")
                            }
                        );
                    }
                    Err(message) => {
                        if message.contains("отладка остановлена") {
                            self.status = "Остановлено пользователем".to_string();
                        } else {
                            self.status = format!("Ошибка выполнения: {}", message);
                        }
                    }
                }
            }
        }
    }

    /// Drains all pending events from the worker thread.
    fn poll(&mut self) {
        let Some(session) = self.session.clone() else {
            return;
        };
        while let Some(event) = session.try_recv() {
            self.apply_debug_event(event);
            if self.session.is_none() {
                break;
            }
        }
    }

    /// Sends a debugger command to the active worker.
    fn send_command(&mut self, command: DebugCommand) -> bool {
        let Some(session) = self.session.clone() else {
            return false;
        };
        if session.send_command(command) {
            self.paused = false;
            self.status = match command {
                DebugCommand::Pause => "Запрошена пауза...".to_string(),
                DebugCommand::Stop => "Останавливается...".to_string(),
                _ => "Выполняется...".to_string(),
            };
            true
        } else {
            false
        }
    }

    /// Parses breakpoints and starts a real debug session.
    fn start(&mut self) -> Result<(), String> {
        if self.session.is_some() {
            return Err("Отладчик уже запущен".to_string());
        }
        let set = BreakpointSet::from_text(&self.breakpoints_text)?;
        let session = SharedDebugSession::spawn(&self.source, set.entries())?;
        self.session = Some(session);
        self.paused = false;
        self.status = "Запущен".to_string();
        self.pause_reason.clear();
        self.current_line = None;
        self.stack.clear();
        self.locals.clear();
        self.history.clear();
        self.selected_step = None;
        self.output.clear();
        self.result_text.clear();
        Ok(())
    }

    /// Toggles a breakpoint on the line where execution is paused.
    fn toggle_current_breakpoint(&mut self) -> Result<(), String> {
        let Some(line) = self.current_line else {
            return Err("Нет текущей строки: остановитесь на точке останова или шаге".to_string());
        };
        let mut set = BreakpointSet::from_text(&self.breakpoints_text)?;
        set.toggle(line);
        self.breakpoints_text = set.to_text();
        Ok(())
    }

    /// Runs the module to completion and records a post-mortem trace.
    fn run_trace(&mut self) {
        self.trace_error = None;
        match remove_1c::lang::trace_module(&self.source) {
            Ok(trace) => {
                if trace.is_empty() {
                    self.trace_error =
                        Some("Модуль не выполнил ни одного оператора".to_string());
                }
                self.trace = Some(trace);
                self.trace_cursor = TraceCursor::new();
            }
            Err(e) => {
                self.trace = None;
                self.trace_error = Some(format!("Ошибка трассировки: {}", e));
            }
        }
    }

    /// Stops any worker and clears session-dependent fields.
    fn stop_session(&mut self) {
        if let Some(session) = self.session.take() {
            session.send_command(DebugCommand::Stop);
        }
        self.paused = false;
    }
}

impl App {
    fn load_query_console_state(ctx: &egui::Context) -> QueryConsoleState {
        ctx.data(|d| d.get_temp::<QueryConsoleState>(egui::Id::unique(QUERY_CONSOLE_KEY)))
            .unwrap_or_default()
    }

    fn store_query_console_state(ctx: &egui::Context, state: &QueryConsoleState) {
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique(QUERY_CONSOLE_KEY), state.clone());
        });
    }

    fn load_debugger_state(ctx: &egui::Context) -> DesignerDebuggerState {
        ctx.data(|d| d.get_temp::<DesignerDebuggerState>(egui::Id::unique(DESIGNER_DEBUG_KEY)))
            .unwrap_or_default()
    }

    fn store_debugger_state(ctx: &egui::Context, state: &DesignerDebuggerState) {
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique(DESIGNER_DEBUG_KEY), state.clone());
        });
    }

    /// True while a text field of the query console/debugger panels owns the
    /// keyboard focus, so configurator shortcuts do not steal typed keys.
    pub(super) fn devtools_text_focused(ctx: &egui::Context) -> bool {
        let focused = ctx.memory(|m| m.focused());
        matches!(
            focused,
            Some(id)
                if id == egui::Id::unique(QUERY_EDITOR_ID)
                    || id == egui::Id::unique(QUERY_PARAMS_ID)
                    || id == egui::Id::unique(DEBUG_SOURCE_ID)
                    || id == egui::Id::unique(DEBUG_BREAKPOINTS_ID)
        )
    }

    /// True when `pt` lies over one of the open developer-tool windows.
    pub(super) fn devtools_pointer_captured(ctx: &egui::Context, pt: egui::Pos2) -> bool {
        if settings_window::pointer_captured(ctx, pt) {
            return true;
        }
        let query = Self::load_query_console_state(ctx);
        if query.open && query.last_rect.contains(pt) {
            return true;
        }
        let debug = Self::load_debugger_state(ctx);
        debug.open && debug.last_rect.contains(pt)
    }

    pub(super) fn set_query_console_open(ctx: &egui::Context, open: bool) {
        let mut state = Self::load_query_console_state(ctx);
        state.open = open;
        Self::store_query_console_state(ctx, &state);
    }

    fn toggle_query_console(ctx: &egui::Context) {
        let mut state = Self::load_query_console_state(ctx);
        state.open = !state.open;
        Self::store_query_console_state(ctx, &state);
    }

    /// Opens or closes the designer module debugger panel (F3 / module editor).
    fn open_designer_debugger(&mut self, ctx: &egui::Context) {
        let mut state = Self::load_debugger_state(ctx);
        if state.open {
            state.stop_session();
            state.open = false;
        } else {
            state.open = true;
            if self.module_window_open {
                state.source = self.module_buf.clone();
                state.object = self.module_title.clone();
            } else if self.editor_open {
                if let Some(project) = self.project.as_ref() {
                    if let Some(source) = object_module_source(project, &self.editor_object) {
                        state.source = source;
                        state.object = self.editor_object.clone();
                    }
                }
            }
            state.status = "Не запущен".to_string();
            state.paused = false;
            state.pause_reason.clear();
            state.current_line = None;
            state.stack.clear();
            state.locals.clear();
            state.history.clear();
            state.selected_step = None;
            state.output.clear();
            state.result_text.clear();
            state.trace_error = None;
        }
        Self::store_debugger_state(ctx, &state);
    }

    /// Opens the debugger panel prefilled with given module source/object.
    fn open_designer_debugger_with(&mut self, ctx: &egui::Context, source: String, object: String) {
        let mut state = Self::load_debugger_state(ctx);
        state.stop_session();
        state.open = true;
        state.source = source;
        state.object = object;
        state.status = "Не запущен".to_string();
        state.pause_reason.clear();
        state.current_line = None;
        state.stack.clear();
        state.locals.clear();
        state.history.clear();
        state.selected_step = None;
        state.output.clear();
        state.result_text.clear();
        state.trace = None;
        state.trace_error = None;
        Self::store_debugger_state(ctx, &state);
    }

    /// Executes the query console's current query against the selected
    /// database source and stores the result/error in `state`.
    fn run_query_console_action(&mut self, state: &mut QueryConsoleState) {
        let params = match query_console::parse_query_params(&state.params_text) {
            Ok(params) => params,
            Err(e) => {
                let message = format!("Ошибка параметров запроса: {}", e);
                state.result = Some(QueryConsoleResult::parse_error(message.clone()));
                state.status = message;
                state.elapsed_ms = None;
                return;
            }
        };
        let started = std::time::Instant::now();
        let model = self.project.as_ref().map(|project| &project.model);
        let base = Some(&self.session.db);
        let result = match query_console::resolve_query_db(state.source, model, base) {
            Ok(db) => query_console::execute_query_console(&db, &state.query, &params),
            Err(e) => QueryConsoleResult::execution_error(e),
        };
        let elapsed = started.elapsed().as_millis();
        state.elapsed_ms = Some(elapsed);
        state.status = if result.is_success() {
            format!(
                "{} за {} мс; источник: {}",
                result.message,
                elapsed,
                state.source.label()
            )
        } else {
            result.message.clone()
        };
        state.result = Some(result);
    }

    /// Handles designer-mode developer tools every frame: F3 (redirected from
    /// the legacy debug window), F6 query console, and painting both windows.
    pub(super) fn handle_designer_devtools(&mut self, ctx: &egui::Context) {
        // app_ui/menu toggle `debug_window_open` on F3; in the configurator
        // that toggles this panel instead of the generic enterprise window.
        if self.debug_window_open {
            self.debug_window_open = false;
            self.open_designer_debugger(ctx);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F6))
            && !Self::devtools_text_focused(ctx)
        {
            Self::toggle_query_console(ctx);
        }
        self.draw_designer_query_console(ctx);
        self.draw_designer_debugger(ctx);
    }

    fn draw_designer_query_console(&mut self, ctx: &egui::Context) {
        let mut state = Self::load_query_console_state(ctx);
        if state.open {
            let mut open = true;
            let mut run_clicked = false;
            let mut clear_clicked = false;
            let mut copy_clicked = false;
            let mut close_clicked = false;
            let response = egui::Window::new("Консоль запросов")
                .id(egui::Id::unique("remove1c_designer_query_console_window"))
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_size([860.0, 620.0])
                .min_size([460.0, 300.0])
                .show(ctx, |ui| {
                    ui.label("Запрос 1С (текст запроса, кириллица поддерживается):");
                    let editor = egui::TextEdit::multiline(&mut state.query)
                        .id(egui::Id::unique(QUERY_EDITOR_ID))
                        .code_editor()
                        .desired_rows(8)
                        .desired_width(f32::INFINITY)
                        .hint_text("ВЫБРАТЬ ... ИЗ Справочник.Номенклатура");
                    let editor_response = ui.add(editor);
                    if editor_response.has_focus()
                        && ui.input_mut(|i| {
                            i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter)
                        })
                    {
                        run_clicked = true;
                    }
                    ui.horizontal(|ui| {
                        ui.label("Параметры:");
                        ui.add(
                            egui::TextEdit::singleline(&mut state.params_text)
                                .id(egui::Id::unique(QUERY_PARAMS_ID))
                                .hint_text("&Имя = значение; ...")
                                .desired_width(260.0),
                        );
                        ui.label("База:");
                        egui::ComboBox::from_id_salt("query_console_db_source")
                            .selected_text(state.source.label())
                            .width(240.0)
                            .show_ui(ui, |ui| {
                                for mode in query_console::QueryDbMode::ALL {
                                    ui.selectable_value(&mut state.source, mode, mode.label());
                                }
                            });
                    });
                    ui.label(egui::RichText::new(state.source.hint()).weak());
                    ui.horizontal(|ui| {
                        if ui
                            .button("Выполнить (Ctrl+Enter)")
                            .on_hover_text("Выполнить запрос против выбранной базы")
                            .clicked()
                        {
                            run_clicked = true;
                        }
                        if ui
                            .button("Очистить")
                            .on_hover_text("Очистить текст запроса, параметры и результат")
                            .clicked()
                        {
                            clear_clicked = true;
                        }
                        let can_copy = state
                            .result
                            .as_ref()
                            .map(|result| result.is_success())
                            .unwrap_or(false);
                        if ui
                            .add_enabled(can_copy, egui::Button::new("Копировать результат"))
                            .on_hover_text("Скопировать таблицу результата в буфер (TSV)")
                            .clicked()
                        {
                            copy_clicked = true;
                        }
                        if ui.button("Закрыть").clicked() {
                            close_clicked = true;
                        }
                    });
                    ui.separator();
                    match &state.result {
                        Some(result) if result.is_success() => {
                            ui.label(egui::RichText::new(&state.status).strong());
                            if result.rows.is_empty() {
                                ui.label(
                                    egui::RichText::new("Результат не содержит строк.")
                                        .weak(),
                                );
                            }
                            egui::ScrollArea::both()
                                .id_salt("query_console_result_scroll")
                                .auto_shrink([false, false])
                                .max_height(360.0)
                                .show(ui, |ui| {
                                    egui::Grid::new("query_console_result_grid")
                                        .striped(true)
                                        .min_col_width(60.0)
                                        .show(ui, |ui| {
                                            for column in &result.columns {
                                                ui.label(
                                                    egui::RichText::new(column).strong(),
                                                );
                                            }
                                            ui.end_row();
                                            for row in &result.rows {
                                                for cell in row {
                                                    ui.label(cell);
                                                }
                                                ui.end_row();
                                            }
                                        });
                                });
                        }
                        Some(result) => {
                            ui.label(
                                egui::RichText::new("Ошибка запроса")
                                    .strong()
                                    .color(egui::Color32::from_rgb(0xA6, 0x2A, 0x00)),
                            );
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&result.message)
                                        .color(egui::Color32::from_rgb(0xA6, 0x2A, 0x00)),
                                )
                                .selectable(true)
                                .wrap(),
                            );
                        }
                        None => {
                            ui.label(egui::RichText::new(&state.status).weak());
                        }
                    }
                });
            if let Some(response) = response {
                state.last_rect = response.response.rect;
            }
            if run_clicked {
                self.run_query_console_action(&mut state);
            }
            if clear_clicked {
                state.query.clear();
                state.params_text.clear();
                state.result = None;
                state.elapsed_ms = None;
                state.status = "Очищено. Введите запрос 1С и нажмите «Выполнить».".to_string();
            }
            if copy_clicked {
                if let Some(result) = &state.result {
                    ctx.copy_text(result.to_table_text());
                    state.status = format!(
                        "Таблица результата скопирована в буфер (строк {}).",
                        result.row_count
                    );
                }
            }
            if !open || close_clicked {
                state.open = false;
                state.last_rect = egui::Rect::NOTHING;
            }
        } else {
            state.last_rect = egui::Rect::NOTHING;
        }
        Self::store_query_console_state(ctx, &state);
    }

    fn draw_designer_debugger(&mut self, ctx: &egui::Context) {
        let mut state = Self::load_debugger_state(ctx);
        state.poll();
        if state.open {
            let mut open = true;
            let mut start_clicked = false;
            let mut command: Option<DebugCommand> = None;
            let mut toggle_bp_clicked = false;
            let mut clear_bp_clicked = false;
            let mut trace_clicked = false;
            let mut trace_back = false;
            let mut trace_forward = false;
            let mut trace_clear = false;
            let mut seek_trace: Option<usize> = None;
            let mut clicked_history: Option<usize> = None;
            let mut close_clicked = false;
            let active = state.is_active();
            let paused = state.paused && active;
            let response = egui::Window::new("Отладчик")
                .id(egui::Id::unique("remove1c_designer_debugger_window"))
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_size([860.0, 680.0])
                .min_size([460.0, 320.0])
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Модуль:");
                        if state.object.is_empty() {
                            ui.label(egui::RichText::new("(текст модуля)").weak());
                        } else {
                            ui.label(egui::RichText::new(&state.object).strong());
                        }
                        ui.label(egui::RichText::new("Ctrl+Enter — запустить").weak());
                    });
                    egui::ScrollArea::vertical()
                        .id_salt("designer_debug_source_scroll")
                        .max_height(170.0)
                        .show(ui, |ui| {
                            let response = ui.add(
                                egui::TextEdit::multiline(&mut state.source)
                                    .id(egui::Id::unique(DEBUG_SOURCE_ID))
                                    .code_editor()
                                    .desired_rows(10)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("// Модуль объекта"),
                            );
                            if response.has_focus()
                                && ui.input_mut(|i| {
                                    i.consume_key(
                                        egui::Modifiers::COMMAND,
                                        egui::Key::Enter,
                                    )
                                })
                            {
                                start_clicked = true;
                            }
                        });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Точки останова (строки; условие: «3: А > 1»):");
                        ui.add(
                            egui::TextEdit::singleline(&mut state.breakpoints_text)
                                .id(egui::Id::unique(DEBUG_BREAKPOINTS_ID))
                                .desired_width(220.0)
                                .hint_text("3, 5: А > 1"),
                        );
                        if ui
                            .add_enabled(
                                paused && state.current_line.is_some(),
                                egui::Button::new("Точка на текущей"),
                            )
                            .on_hover_text(
                                "Добавить/снять точку останова на строке паузы \
                                 (применится при следующем запуске)",
                            )
                            .clicked()
                        {
                            toggle_bp_clicked = true;
                        }
                        if ui
                            .add_enabled(
                                !state.breakpoints_text.trim().is_empty(),
                                egui::Button::new("Очистить точки"),
                            )
                            .clicked()
                        {
                            clear_bp_clicked = true;
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!active, egui::Button::new("Запустить"))
                            .clicked()
                        {
                            start_clicked = true;
                        }
                        if ui
                            .add_enabled(paused, egui::Button::new("Продолжить"))
                            .clicked()
                        {
                            command = Some(DebugCommand::Continue);
                        }
                        if ui
                            .add_enabled(paused, egui::Button::new("Шаг с заходом"))
                            .clicked()
                        {
                            command = Some(DebugCommand::StepInto);
                        }
                        if ui
                            .add_enabled(paused, egui::Button::new("Шаг через"))
                            .clicked()
                        {
                            command = Some(DebugCommand::StepOver);
                        }
                        if ui
                            .add_enabled(paused, egui::Button::new("Шаг из"))
                            .clicked()
                        {
                            command = Some(DebugCommand::StepOut);
                        }
                        if ui
                            .add_enabled(active && !state.paused, egui::Button::new("Пауза"))
                            .clicked()
                        {
                            command = Some(DebugCommand::Pause);
                        }
                        if ui
                            .add_enabled(active, egui::Button::new("Стоп"))
                            .clicked()
                        {
                            command = Some(DebugCommand::Stop);
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!active, egui::Button::new("Трассировка"))
                            .on_hover_text(
                                "Выполнить модуль целиком и записать трассу операторов",
                            )
                            .clicked()
                        {
                            trace_clicked = true;
                        }
                        if ui
                            .add_enabled(state.trace.is_some(), egui::Button::new("Шаг назад"))
                            .clicked()
                        {
                            trace_back = true;
                        }
                        if ui
                            .add_enabled(state.trace.is_some(), egui::Button::new("Шаг вперёд"))
                            .clicked()
                        {
                            trace_forward = true;
                        }
                        if ui
                            .add_enabled(state.trace.is_some(), egui::Button::new("Очистить трассу"))
                            .clicked()
                        {
                            trace_clear = true;
                        }
                        if ui.button("Закрыть").clicked() {
                            close_clicked = true;
                        }
                    });
                    ui.separator();
                    ui.label(if state.status.is_empty() {
                        "Не запущен"
                    } else {
                        &state.status
                    });
                    if state.paused {
                        if let Some(line) = state.current_line {
                            ui.label(format!(
                                "Текущая строка: {} — {}",
                                line, state.pause_reason
                            ));
                        }
                    }
                    ui.columns(2, |columns| {
                        columns[0].label("Стек вызовов:");
                        egui::ScrollArea::vertical()
                            .id_salt("designer_debug_stack_scroll")
                            .max_height(100.0)
                            .show(&mut columns[0], |ui| {
                                if state.stack.is_empty() {
                                    ui.label("—");
                                } else {
                                    for frame in &state.stack {
                                        ui.label(frame);
                                    }
                                }
                            });
                        columns[1].label("Локальные переменные:");
                        egui::ScrollArea::vertical()
                            .id_salt("designer_debug_locals_scroll")
                            .max_height(100.0)
                            .show(&mut columns[1], |ui| {
                                if state.locals.is_empty() {
                                    ui.label("—");
                                } else {
                                    for (name, value) in &state.locals {
                                        ui.label(format!("{} = {}", name, value));
                                    }
                                }
                            });
                    });
                    if let Some(trace) = &state.trace {
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!(
                                "Трасса выполнения: {}",
                                state.trace_cursor.position_text(trace)
                            ))
                            .strong(),
                        );
                        if let Some(entry) = state.trace_cursor.current(trace) {
                            ui.label(format_trace_entry(entry));
                            let locals = format_trace_locals(entry);
                            ui.label(if locals.is_empty() {
                                "Локальные переменные шага: —".to_string()
                            } else {
                                format!(
                                    "Локальные переменные шага: {}",
                                    locals
                                        .iter()
                                        .map(|(name, value)| format!("{} = {}", name, value))
                                        .collect::<Vec<_>>()
                                        .join("; ")
                                )
                            });
                        }
                        egui::ScrollArea::vertical()
                            .id_salt("designer_debug_trace_list")
                            .max_height(100.0)
                            .show(ui, |ui| {
                                for (index, entry) in trace.entries.iter().enumerate() {
                                    let label = format!(
                                        "{}: {}",
                                        index + 1,
                                        format_trace_entry(entry)
                                    );
                                    if ui
                                        .selectable_label(
                                            index == state.trace_cursor.index(),
                                            label,
                                        )
                                        .clicked()
                                    {
                                        seek_trace = Some(index);
                                    }
                                }
                            });
                    }
                    if let Some(error) = &state.trace_error {
                        ui.label(
                            egui::RichText::new(error)
                                .color(egui::Color32::from_rgb(0xA6, 0x2A, 0x00)),
                        );
                    }
                    ui.separator();
                    ui.label("История шагов (трасса отладчика):");
                    egui::ScrollArea::vertical()
                        .id_salt("designer_debug_history_scroll")
                        .max_height(110.0)
                        .show(ui, |ui| {
                            if state.history.is_empty() {
                                ui.label("—");
                            } else {
                                for (index, record) in state.history.iter().enumerate() {
                                    let label = format!("{}: {}", record.title, record.summary);
                                    if ui
                                        .selectable_label(
                                            state.selected_step == Some(index),
                                            label,
                                        )
                                        .clicked()
                                    {
                                        clicked_history = Some(index);
                                    }
                                }
                            }
                        });
                    if let Some(record) = state
                        .selected_step
                        .and_then(|index| state.history.get(index))
                    {
                        ui.label(
                            egui::RichText::new(format!(
                                "Выбран {}: {} | стек: {} | переменные: {}",
                                record.title,
                                record.summary,
                                if record.stack.is_empty() {
                                    "—".to_string()
                                } else {
                                    record.stack.join(" > ")
                                },
                                if record.locals.is_empty() {
                                    "—".to_string()
                                } else {
                                    record
                                        .locals
                                        .iter()
                                        .map(|(name, value)| format!("{} = {}", name, value))
                                        .collect::<Vec<_>>()
                                        .join("; ")
                                }
                            ))
                            .weak(),
                        );
                    }
                    if !state.output.is_empty() {
                        ui.separator();
                        ui.label("Вывод модуля (Сообщить):");
                        for line in &state.output {
                            ui.label(line);
                        }
                    }
                    if !state.result_text.is_empty() {
                        ui.label(&state.result_text);
                    }
                    ui.label(
                        egui::RichText::new(
                            "Модуль выполняется в отдельном интерпретаторе без базы проекта \
                             (запросы к базе проекта доступны в «Консоли запросов», F6).",
                        )
                        .weak(),
                    );
                });
            if let Some(response) = response {
                state.last_rect = response.response.rect;
            }
            if start_clicked && !state.is_active() {
                if let Err(e) = state.start() {
                    state.status = format!("Ошибка запуска: {}", e);
                }
            }
            if let Some(command) = command {
                state.send_command(command);
            }
            if toggle_bp_clicked {
                if let Err(e) = state.toggle_current_breakpoint() {
                    state.status = e;
                }
            }
            if clear_bp_clicked {
                state.breakpoints_text.clear();
            }
            if trace_clicked && !state.is_active() {
                state.run_trace();
            }
            if trace_back {
                if let Some(trace) = &state.trace {
                    state.trace_cursor.step_backward(trace);
                }
            }
            if trace_forward {
                if let Some(trace) = &state.trace {
                    state.trace_cursor.step_forward(trace);
                }
            }
            if let Some(index) = seek_trace {
                if let Some(trace) = &state.trace {
                    state.trace_cursor.seek(trace, index);
                }
            }
            if trace_clear {
                state.trace = None;
                state.trace_cursor = TraceCursor::new();
                state.trace_error = None;
            }
            if let Some(index) = clicked_history {
                state.selected_step = Some(index);
            }
            if !open || close_clicked {
                state.stop_session();
                state.open = false;
                state.last_rect = egui::Rect::NOTHING;
            }
        } else {
            state.last_rect = egui::Rect::NOTHING;
        }
        Self::store_debugger_state(ctx, &state);
    }
}

#[cfg(test)]
mod devtools_tests {
    use super::*;
    use remove_1c::designer::query_console::QueryConsoleOutcome;
    use std::time::Duration;

    fn demo_project() -> (App, egui::Context) {
        let mut session = Session::new();
        session.seed_gui_demo();
        let model = ConfigModel::from_configuration(&session.db.config);
        let mut app = App::blank();
        app.mode_designer = true;
        app.session = session;
        app.project = Some(Project::new(model));
        (app, egui::Context::default())
    }

    #[test]
    fn query_console_action_runs_against_project_and_session_base() {
        let (mut app, _ctx) = demo_project();
        let mut state = QueryConsoleState {
            query: "ВЫБРАТЬ Наименование ИЗ Номенклатура УПОРЯДОЧИТЬ ПО Наименование"
                .to_string(),
            source: query_console::QueryDbMode::SessionBase,
            ..Default::default()
        };
        app.run_query_console_action(&mut state);
        let result = state.result.as_ref().expect("result");
        assert_eq!(result.outcome, QueryConsoleOutcome::Success, "{}", result.message);
        assert_eq!(result.columns, vec!["Наименование"]);
        assert_eq!(result.row_count, 2);
        assert!(state.status.contains("строк 2"), "{}", state.status);
        assert!(state.elapsed_ms.is_some());

        // Default mode merges the project model onto a copy of the session
        // base, keeping its records.
        let mut merged = QueryConsoleState {
            query: "ВЫБРАТЬ Наименование ИЗ Номенклатура".to_string(),
            ..Default::default()
        };
        assert_eq!(
            merged.source,
            query_console::QueryDbMode::BaseWithModel
        );
        app.run_query_console_action(&mut merged);
        let result = merged.result.as_ref().expect("merged result");
        assert_eq!(result.outcome, QueryConsoleOutcome::Success, "{}", result.message);
        assert_eq!(result.row_count, 2);

        // Parameters are applied from the parameter line.
        state.query =
            "ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Наименование = &Имя".to_string();
        state.params_text = "&Имя = \"Демо-товар\"".to_string();
        app.run_query_console_action(&mut state);
        let result = state.result.as_ref().unwrap();
        assert_eq!(result.row_count, 1);
        assert_eq!(result.rows[0][0], "Демо-товар");

        // Parameter syntax errors are shown as parse errors.
        state.params_text = "ИмяБезРавно".to_string();
        app.run_query_console_action(&mut state);
        let result = state.result.as_ref().unwrap();
        assert_eq!(result.outcome, QueryConsoleOutcome::ParseError);
        assert!(result.message.contains("Ошибка параметров запроса"));

        // Query syntax errors and unknown tables are reported distinctly.
        state.params_text.clear();
        state.query = "ВЫБРАТЬ ИЗ Номенклатура".to_string();
        app.run_query_console_action(&mut state);
        assert_eq!(
            state.result.as_ref().unwrap().outcome,
            QueryConsoleOutcome::ParseError
        );
        state.query = "ВЫБРАТЬ * ИЗ НетТакойТаблицы".to_string();
        app.run_query_console_action(&mut state);
        let result = state.result.as_ref().unwrap();
        assert_eq!(result.outcome, QueryConsoleOutcome::ExecutionError);
        assert!(result.message.starts_with("Ошибка выполнения запроса:"));
    }

    #[test]
    fn debugger_state_drives_real_session_with_breakpoints_and_steps() {
        let mut state = DesignerDebuggerState {
            source: "А = 1;\nА = А + 1;\nА = А + 1;\nСообщить(А);".to_string(),
            breakpoints_text: "3".to_string(),
            ..Default::default()
        };
        state.start().expect("start session");
        assert!(state.is_active());
        // Starting twice while active is refused, not silently duplicated.
        assert!(state.start().is_err());

        // Wait for the breakpoint pause event (worker thread).
        let session = state.session.clone().unwrap();
        let event = session
            .recv_timeout(Duration::from_secs(2))
            .expect("pause event");
        state.apply_debug_event(event);
        assert!(state.paused);
        assert_eq!(state.current_line, Some(3));
        assert_eq!(state.pause_reason, "Точка останова (строка 3)");
        assert_eq!(state.locals.len(), 1);
        assert_eq!(state.locals[0], ("а".to_string(), "2".to_string()));
        assert_eq!(state.history.len(), 1);
        assert!(state.status.contains("строка 3"));

        // Toggle a breakpoint on the paused line via the model.
        state.toggle_current_breakpoint().unwrap();
        assert_eq!(state.breakpoints_text, "");
        state.toggle_current_breakpoint().unwrap();
        assert_eq!(state.breakpoints_text, "3");

        // Step to the next statement.
        assert!(state.send_command(DebugCommand::StepInto));
        assert!(!state.paused);
        let event = session
            .recv_timeout(Duration::from_secs(2))
            .expect("step event");
        state.apply_debug_event(event);
        assert!(state.paused);
        assert_eq!(state.current_line, Some(4));
        assert_eq!(state.history.len(), 2);
        assert_eq!(state.locals[0].1, "3");

        // Continue to completion; Сообщить output and globals are captured.
        assert!(state.send_command(DebugCommand::Continue));
        let event = session
            .recv_timeout(Duration::from_secs(2))
            .expect("finish event");
        state.apply_debug_event(event);
        assert!(!state.is_active());
        assert_eq!(state.status, "Завершено");
        assert_eq!(state.output, vec!["3".to_string()]);
        assert!(state.result_text.contains("а = 3"), "{}", state.result_text);
        // History keeps the recorded step trace after completion.
        assert_eq!(state.history.len(), 2);
    }

    #[test]
    fn debugger_trace_and_breakpoint_text_errors_are_reported() {
        let mut state = DesignerDebuggerState {
            source: "А = 1;\nА = А + 2;".to_string(),
            breakpoints_text: "abc".to_string(),
            ..Default::default()
        };
        let error = state.start().unwrap_err();
        assert!(error.contains("точке останова"), "{}", error);
        assert!(!state.is_active());

        state.breakpoints_text.clear();
        state.run_trace();
        let trace = state.trace.as_ref().expect("trace");
        assert_eq!(trace.len(), 2);
        assert_eq!(state.trace_cursor.position_text(trace), "шаг 1 из 2");
        assert!(state.trace_cursor.step_forward(trace));
        assert_eq!(state.trace_cursor.position_text(trace), "шаг 2 из 2");
        assert_eq!(state.trace_cursor.current(trace).unwrap().line, 2);

        state.source = "Это не модуль ((( ".to_string();
        state.run_trace();
        assert!(state.trace.is_none());
        assert!(state.trace_error.as_deref().unwrap().contains("Ошибка трассировки"));
    }

    #[test]
    fn devtools_windows_render_and_f3_f6_toggle_them() {
        let (mut app, ctx) = demo_project();
        App::set_query_console_open(&ctx, true);
        app.debug_window_open = true;
        for _ in 0..2 {
            let mut out = ctx.run_pass(egui::RawInput::default(), |ctx| {
                app.handle_designer_devtools(ctx);
            });
            out.textures_delta.clear();
        }
        assert!(!app.debug_window_open, "F3 flag is consumed by the designer");
        let query = App::load_query_console_state(&ctx);
        assert!(query.open);
        assert_ne!(query.last_rect, egui::Rect::NOTHING);
        let debug = App::load_debugger_state(&ctx);
        assert!(debug.open);
        assert_ne!(debug.last_rect, egui::Rect::NOTHING);
        assert!(
            App::devtools_pointer_captured(&ctx, query.last_rect.center()),
            "clicks over the console must be captured"
        );

        // A second F3 toggle closes the debugger panel.
        app.debug_window_open = true;
        let mut out = ctx.run_pass(egui::RawInput::default(), |ctx| {
            app.handle_designer_devtools(ctx);
        });
        out.textures_delta.clear();
        assert!(!App::load_debugger_state(&ctx).open);

        // F6 toggles the query console when no devtools text field has focus.
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::F6,
                physical_key: Some(egui::Key::F6),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut out = ctx.run_pass(input, |ctx| {
            app.handle_designer_devtools(ctx);
        });
        out.textures_delta.clear();
        assert!(!App::load_query_console_state(&ctx).open);
    }
}
