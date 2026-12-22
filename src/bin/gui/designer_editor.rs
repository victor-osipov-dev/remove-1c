use super::*;
use remove_1c::designer::model::{FormAttrDef, FormCommandDef, FormDef, FormElementDef};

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
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S)) {
            apply_clicked = true;
        }
        if apply_clicked {
            self.apply_module(now);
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
