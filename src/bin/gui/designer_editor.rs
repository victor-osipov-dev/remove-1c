use super::*;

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


    /// Floating module editor window (light 1C visuals, real multiline text
    /// editor with caret, selection, clipboard and undo built into egui).
    pub(super) fn draw_module_window(&mut self, ctx: &egui::Context, now: f64) {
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
