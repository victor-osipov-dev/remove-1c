use super::*;

impl App {
    /// Metadata object under the selected tree row, when the row is the
    /// object itself (child rows have their own delete buttons).
    pub(super) fn selected_designer_object(&self) -> Option<(ObjectKind, String)> {
        selected_object(&self.project.as_ref()?.model, &self.designer_sel)
    }


    /// Action under the pointer in the «Действия» menu (disabled rows and
    /// separators return `None`, the menu stays open for them).
    pub(super) fn designer_action_at(
        &self,
        pos: egui::Pos2,
        rect: egui::Rect,
    ) -> Option<DesignerAction> {
        if !rect.contains(pos) {
            return None;
        }
        let mut top = rect.top() + 2.0;
        for row in designer_action_rows(self.selected_designer_object().is_some()) {
            let height = match row {
                DesignerMenuRow::Sep => MENU_SEP_H,
                DesignerMenuRow::Action(..) => MENU_ROW_H,
            };
            let row_rect = egui::Rect::from_min_size(
                egui::pos2(rect.left(), top),
                egui::vec2(rect.width(), height),
            );
            if row_rect.contains(pos) {
                return match row {
                    DesignerMenuRow::Action(action, _, true) => Some(action),
                    _ => None,
                };
            }
            top += height;
        }
        None
    }

    pub(super) fn run_designer_action(&mut self, action: DesignerAction, now: f64) {
        match action {
            DesignerAction::Add(kind) => self.add_designer_object(kind, now),
            DesignerAction::Delete => self.request_delete_designer_object(now),
            DesignerAction::LoadFormExtensions => self.reload_project_form_extensions(now),
        }
    }

    /// Click on one of the small action-band icons of the configuration panel
    /// (to the right of «Действия» and «+»). Each icon invokes an existing
    /// configurator action instead of being decorative.
    pub(super) fn run_designer_panel_action(
        &mut self,
        icon: designer_skin::PanelActionIcon,
        now: f64,
        ctx: &egui::Context,
    ) {
        use designer_skin::PanelActionIcon as Icon;
        match icon {
            Icon::Edit => {
                let key = self.designer_sel.clone();
                if key.starts_with("obj:") {
                    self.clear_object_editor_minimized(ctx);
                    self.open_editor_for_key(&key);
                } else {
                    self.notify("Выберите объект в дереве конфигурации", now);
                }
            }
            Icon::Copy => self.run_bar_action(BarAction::Copy, now),
            Icon::Delete => self.request_delete_designer_object(now),
            Icon::Up | Icon::Down => {
                let rows = self.designer_rows_cached();
                let Some(pos) = rows.iter().position(|r| r.key == self.designer_sel) else {
                    self.notify("Выберите строку дерева", now);
                    return;
                };
                let next = if matches!(icon, Icon::Up) {
                    pos.checked_sub(1)
                } else if pos + 1 < rows.len() {
                    Some(pos + 1)
                } else {
                    None
                };
                if let Some(idx) = next {
                    let key = rows[idx].key.clone();
                    self.select_node(key);
                } else {
                    self.notify(
                        if matches!(icon, Icon::Up) {
                            "Выше строк нет"
                        } else {
                            "Ниже строк нет"
                        },
                        now,
                    );
                }
            }
            Icon::List => {
                let rows = self.designer_rows_cached();
                let Some((key, expandable, expanded)) = rows
                    .iter()
                    .find(|r| r.key == self.designer_sel)
                    .map(|r| (r.key.clone(), r.expandable, r.expanded))
                else {
                    self.notify("Выберите ветку дерева", now);
                    return;
                };
                if !expandable {
                    self.notify("Выбранная строка не раскрывается", now);
                    return;
                }
                if expanded {
                    self.designer_expanded.remove(&key);
                } else {
                    self.designer_expanded.insert(key);
                }
            }
        }
    }


    /// Create an object with a free default name, reveal and select it.
    pub(super) fn add_designer_object(&mut self, kind: NewObjectKind, now: f64) {
        if self.project.is_none() {
            self.notify("Нет открытого проекта", now);
            return;
        }
        let (name, result) = {
            let project = self.project.as_mut().unwrap();
            let name = unique_name(kind.base_name(), &kind.taken_names(&project.model));
            let result = add_object(&mut project.model, kind, &name);
            if result.is_ok() {
                project.mark_dirty();
            }
            (name, result)
        };
        match result {
            Ok(()) => {
                self.refresh_project_view();
                let (key, expand) = created_object_keys(kind, &name);
                self.designer_expanded.extend(expand);
                self.designer_actions_menu = false;
                self.select_node(key);
                self.notify(
                    format!(
                        "Добавлен {} {}",
                        object_kind_label(&kind.object_kind()).to_lowercase(),
                        name
                    ),
                    now,
                );
            }
            Err(e) => self.notify(format!("Не удалось добавить объект: {}", e), now),
        }
    }

    pub(super) fn request_delete_designer_object(&mut self, now: f64) {
        match self.selected_designer_object() {
            Some((kind, name)) => {
                self.designer_actions_menu = false;
                self.designer_delete = Some((kind, name));
            }
            None => self.notify("Выберите объект в дереве конфигурации", now),
        }
    }


    /// Remove the confirmed object and move the selection to its branch.
    pub(super) fn delete_designer_object(&mut self, kind: ObjectKind, name: String, now: f64) {
        if self.project.is_none() {
            self.notify("Нет открытого проекта", now);
            return;
        }
        let result = {
            let project = self.project.as_mut().unwrap();
            let result = remove_object(&mut project.model, &kind, &name);
            if result.is_ok() {
                project.mark_dirty();
            }
            result
        };
        match result {
            Ok(()) => {
                self.refresh_project_view();
                let branch = format!("folder:{}", object_kind_branch(&kind));
                let branch_has_rows = self.session.db.config.objects.iter().any(|o| o.kind == kind);
                self.designer_sel = if branch_has_rows { branch } else { "root".into() };
                self.designer_props = None;
                self.props_scroll = 0.0;
                self.designer_focus = None;
                self.designer_edit.clear();
                self.designer_type_menu = None;
                self.designer_kind_menu = None;
                self.designer_warning = None;
                // Drop the expansion state that pointed into the removed object.
                let prefix = format!("obj:{}", name);
                let child_prefix = format!("{}:", prefix);
                self.designer_expanded
                    .retain(|k| k != &prefix && !k.starts_with(&child_prefix));
                self.designer_actions_menu = false;
                if self.editor_open && self.editor_object == name {
                    self.close_object_editor();
                }
                self.notify(
                    format!("Удалён {} {}", object_kind_label(&kind).to_lowercase(), name),
                    now,
                );
            }
            Err(e) => self.notify(format!("Не удалось удалить объект: {}", e), now),
        }
    }

    pub(super) fn expand_for(&mut self, target: &NodeTarget) {
        match target {
            NodeTarget::PreservedObject { name } => {
                self.designer_expanded.insert(format!("obj:{}", name));
                return;
            }
            NodeTarget::PreservedAttribute { object, .. } => {
                self.designer_expanded.insert(format!("obj:{}", object));
                self.designer_expanded.insert(format!("obj:{}:attrs", object));
                return;
            }
            NodeTarget::PreservedTabular { object, section } => {
                self.designer_expanded.insert(format!("obj:{}", object));
                self.designer_expanded.insert(format!("obj:{}:tabs", object));
                self.designer_expanded.insert(format!("obj:{}:tab:{}", object, section));
                return;
            }
            NodeTarget::PreservedTabularAttribute {
                object, section, ..
            } => {
                self.designer_expanded.insert(format!("obj:{}", object));
                self.designer_expanded.insert(format!("obj:{}:tabs", object));
                self.designer_expanded.insert(format!("obj:{}:tab:{}", object, section));
                return;
            }
            NodeTarget::PreservedForm { object, form } => {
                self.designer_expanded.insert(format!("obj:{}", object));
                self.designer_expanded.insert(format!("obj:{}:forms", object));
                self.designer_expanded.insert(format!("obj:{}:form:{}", object, form));
                return;
            }
            NodeTarget::PreservedFormElement { object, form, .. } => {
                self.designer_expanded.insert(format!("obj:{}", object));
                self.designer_expanded.insert(format!("obj:{}:forms", object));
                self.designer_expanded.insert(format!("obj:{}:form:{}", object, form));
                return;
            }
            _ => {}
        }
        let (object, extra) = match target {
            NodeTarget::Object(o) => (o, None),
            NodeTarget::Attribute { object, section, .. } => (
                object,
                Some(match section {
                    None => "attrs".to_string(),
                    Some(s) => format!("tab:{}", s),
                }),
            ),
            NodeTarget::Tabular { object, section } => (object, Some(format!("tab:{}", section))),
            NodeTarget::Form { object, .. } => (object, Some("forms".to_string())),
            NodeTarget::FormElement { object, form, .. } => {
                (object, Some(format!("form:{}", form)))
            }
            NodeTarget::PreservedObject { .. }
            | NodeTarget::PreservedAttribute { .. }
            | NodeTarget::PreservedTabular { .. }
            | NodeTarget::PreservedTabularAttribute { .. }
            | NodeTarget::PreservedForm { .. }
            | NodeTarget::PreservedFormElement { .. } => return,
        };
        let base = format!("obj:{}", object_ref_name(object));
        self.designer_expanded.insert(base.clone());
        match extra.as_deref() {
            None => {}
            Some("attrs") => {
                self.designer_expanded.insert(format!("{}:attrs", base));
            }
            Some("forms") => {
                self.designer_expanded.insert(format!("{}:forms", base));
            }
            Some(extra) if extra.starts_with("form:") => {
                self.designer_expanded.insert(format!("{}:forms", base));
                self.designer_expanded.insert(format!("{}:{}", base, extra));
            }
            Some(extra) => {
                self.designer_expanded.insert(format!("{}:tabs", base));
                self.designer_expanded.insert(format!("{}:{}", base, extra));
            }
        }
    }

    pub(super) fn select_node(&mut self, key: String) {
        if let Some(target) = self.parse_node_target(&key) {
            self.expand_for(&target);
        }
        self.designer_sel = key.clone();
        self.designer_props = Some(key.clone());
        self.props_scroll = 0.0;
        self.designer_type_menu = None;
        self.designer_kind_menu = None;
        if self
            .designer_warning
            .as_ref()
            .map(|(k, _)| k != &key)
            .unwrap_or(false)
        {
            self.designer_warning = None;
        }
    }


    /// Commit the focused text field. Returns false when the edit failed (the
    /// field keeps the focus and the buffer so it can be corrected).
    /// Commit the inline property editor (if any) and record an undo snapshot
    /// only when a field was actually being edited.
    pub(super) fn try_commit_focus(&mut self, now: f64) -> bool {
        let mut ok = true;
        if self.designer_focus.is_some() {
            let before = self.project.as_ref().map(|p| p.model.clone());
            ok = self.try_commit_focus_inner(now);
            self.record_undo_snapshot(before);
        }
        if ok && self.editor_focus.is_some() {
            ok = self.commit_editor_focus(now);
        }
        ok
    }

    pub(super) fn try_commit_focus_inner(&mut self, now: f64) -> bool {
        let Some((node, field)) = self.designer_focus.clone() else {
            return true;
        };
        let Some(target) = self.parse_node_target(&node) else {
            self.designer_focus = None;
            return true;
        };
        let text = self.designer_edit.clone();
        let is_data_path = field == PropField::FormElementDataPath;
        let mut warning: Option<String> = None;
        let result = {
            let Some(project) = self.project.as_mut() else {
                return false;
            };
            match (field, &target) {
                (PropField::ObjectSynonym, NodeTarget::Object(o)) => {
                    editor::set_object_synonym(project, o, &text)
                }
                (PropField::ObjectSynonym, NodeTarget::PreservedObject { name }) => {
                    editor::set_preserved_object_synonym(project, name, &text)
                }
                (
                    PropField::AttrName,
                    NodeTarget::PreservedAttribute { object, attribute },
                ) => editor::rename_preserved_attribute(project, object, attribute, &text),
                (
                    PropField::AttrSynonym,
                    NodeTarget::PreservedAttribute { object, attribute },
                ) => editor::set_preserved_attribute_synonym(project, object, attribute, &text),
                (PropField::ObjectModule, NodeTarget::PreservedObject { name }) => {
                    editor::set_preserved_object_module(project, name, &text)
                }
                (PropField::TabName, NodeTarget::PreservedTabular { object, section }) => {
                    editor::rename_preserved_tabular_section(project, object, section, &text)
                }
                (PropField::TabSynonym, NodeTarget::PreservedTabular { object, section }) => {
                    editor::set_preserved_tabular_section_synonym(project, object, section, &text)
                }
                (
                    PropField::AttrName,
                    NodeTarget::PreservedTabularAttribute {
                        object,
                        section,
                        attribute,
                    },
                ) => editor::rename_preserved_tabular_attribute(
                    project, object, section, attribute, &text,
                ),
                (
                    PropField::AttrSynonym,
                    NodeTarget::PreservedTabularAttribute {
                        object,
                        section,
                        attribute,
                    },
                ) => editor::set_preserved_tabular_attribute_synonym(
                    project, object, section, attribute, &text,
                ),
                (PropField::FormName, NodeTarget::PreservedForm { object, form }) => {
                    editor::rename_preserved_form(project, object, form, &text)
                }
                (PropField::FormModule, NodeTarget::PreservedForm { object, form }) => {
                    editor::set_preserved_form_module(project, object, form, &text)
                }
                (
                    PropField::FormElementName,
                    NodeTarget::PreservedFormElement {
                        object,
                        form,
                        element,
                    },
                ) => editor::rename_preserved_form_element(project, object, form, element, &text),
                (
                    PropField::FormElementKind,
                    NodeTarget::PreservedFormElement {
                        object,
                        form,
                        element,
                    },
                ) => match text.trim().parse::<i64>() {
                    Ok(tag) => editor::set_preserved_form_element_tag(
                        project, object, form, element, tag,
                    ),
                    Err(_) => Err(ModelError::InvalidValue {
                        field: "layout tag",
                        value: text.clone(),
                    }),
                },
                (
                    PropField::AttrSynonym,
                    NodeTarget::Attribute {
                        object,
                        section,
                        attribute,
                    },
                ) => editor::set_attribute_synonym(
                    project,
                    object,
                    section.as_deref(),
                    attribute,
                    &text,
                ),
                (
                    PropField::AttrName,
                    NodeTarget::Attribute {
                        object,
                        section,
                        attribute,
                    },
                ) => match section {
                    None => editor::rename_attribute(project, object, attribute, &text),
                    Some(s) => editor::rename_tabular_attribute(project, object, s, attribute, &text),
                },
                (PropField::TabName, NodeTarget::Tabular { object, section }) => {
                    editor::rename_tabular_section(project, object, section, &text)
                }
                (PropField::TabSynonym, NodeTarget::Tabular { object, section }) => {
                    editor::set_tabular_section_synonym(project, object, section, &text)
                }
                (PropField::FormName, NodeTarget::Form { object, form }) => {
                    editor::rename_form(project, object, form, &text)
                }
                (PropField::FormSynonym, NodeTarget::Form { object, form }) => {
                    editor::set_form_synonym(project, object, form, &text)
                }
                (PropField::ObjectModule, NodeTarget::Object(o)) => {
                    editor::set_object_module(project, o, &text)
                }
                (PropField::FormModule, NodeTarget::Form { object, form }) => {
                    editor::set_form_module(project, object, form, &text)
                }
                (
                    PropField::FormElementName,
                    NodeTarget::FormElement {
                        object,
                        form,
                        element,
                    },
                ) => editor::rename_form_element(project, object, form, element, &text),
                (
                    PropField::FormElementKind,
                    NodeTarget::FormElement {
                        object,
                        form,
                        element,
                    },
                ) => editor::set_form_element_kind(project, object, form, element, &text),
                (
                    PropField::FormElementDataPath,
                    NodeTarget::FormElement {
                        object,
                        form,
                        element,
                    },
                ) => {
                    let data_path = if text.trim().is_empty() {
                        None
                    } else {
                        Some(text.clone())
                    };
                    match editor::set_form_element_data_path(
                        project, object, form, element, data_path,
                    ) {
                        Ok(outcome) => {
                            warning = outcome.warnings.into_iter().next();
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                }
                (
                    PropField::FormElementTitle,
                    NodeTarget::FormElement {
                        object,
                        form,
                        element,
                    },
                ) => {
                    let title = if text.is_empty() { None } else { Some(text.clone()) };
                    editor::set_form_element_title(project, object, form, element, title)
                }
                _ => Ok(()),
            }
        };
        match result {
            Ok(()) => {
                self.designer_focus = None;
                self.designer_edit.clear();
                self.refresh_project_view();
                let renamed = match (&target, field) {
                    (
                        NodeTarget::Attribute {
                            object,
                            section,
                            attribute: _,
                        },
                        PropField::AttrName,
                    ) => {
                        let base = format!("obj:{}", object_ref_name(object));
                        Some(match section {
                            None => format!("{}:attr:{}", base, text),
                            Some(s) => format!("{}:tab:{}:attr:{}", base, s, text),
                        })
                    }
                    (NodeTarget::Tabular { object, section: _ }, PropField::TabName) => Some(format!(
                        "obj:{}:tab:{}",
                        object_ref_name(object),
                        text
                    )),
                    (NodeTarget::Form { object, form: _ }, PropField::FormName) => {
                        Some(format!("obj:{}:form:{}", object_ref_name(object), text))
                    }
                    (
                        NodeTarget::FormElement {
                            object,
                            form,
                            element: _,
                        },
                        PropField::FormElementName,
                    ) => Some(format!(
                        "obj:{}:form:{}:elem:{}",
                        object_ref_name(object),
                        form,
                        text
                    )),
                    _ => None,
                };
                if is_data_path {
                    self.designer_warning = warning.map(|message| (node.clone(), message));
                }
                if let Some(key) = renamed {
                    self.select_node(key);
                }
                true
            }
            Err(e) => {
                self.notify(format!("Не удалось изменить: {}", e), now);
                false
            }
        }
    }

    pub(super) fn type_options(&self) -> Vec<(String, DType)> {
        let mut out = vec![
            ("Строка".to_string(), DType::String),
            (
                "Число(10,2)".to_string(),
                DType::Number {
                    precision: 10,
                    scale: 2,
                },
            ),
            ("Дата".to_string(), DType::Date),
            ("Булево".to_string(), DType::Bool),
            ("Любой".to_string(), DType::Any),
        ];
        if let Some(project) = self.project.as_ref() {
            for c in &project.model.catalogs {
                out.push((
                    format!("Ссылка: {}", c.name),
                    DType::Ref { to: c.name.clone() },
                ));
            }
            for d in &project.model.documents {
                out.push((
                    format!("Ссылка: {}", d.name),
                    DType::Ref { to: d.name.clone() },
                ));
            }
        }
        out
    }

    pub(super) fn apply_type_change(&mut self, ty: DType, now: f64) {
        let Some(node) = self.designer_props.clone() else {
            return;
        };
        let Some(target) = self.parse_node_target(&node) else {
            return;
        };
        let before = self.project.as_ref().map(|p| p.model.clone());
        let result = match &target {
            NodeTarget::Attribute {
                object,
                section,
                attribute,
            } => match self.project.as_mut() {
                Some(project) => match section {
                    None => editor::set_attribute_type(project, object, attribute, ty),
                    Some(s) => editor::set_tabular_attribute_type(project, object, s, attribute, ty),
                },
                None => return,
            },
            NodeTarget::PreservedAttribute { object, attribute } => match self.project.as_mut() {
                Some(project) => {
                    editor::set_preserved_attribute_type(project, object, attribute, ty)
                }
                None => return,
            },
            NodeTarget::PreservedTabularAttribute {
                object,
                section,
                attribute,
            } => match self.project.as_mut() {
                Some(project) => editor::set_preserved_tabular_attribute_type(
                    project, object, section, attribute, ty,
                ),
                None => return,
            },
            _ => Ok(()),
        };
        match result {
            Ok(()) => self.refresh_project_view(),
            Err(e) => self.notify(format!("Не удалось изменить тип: {}", e), now),
        }
        self.record_undo_snapshot(before);
    }


    /// Change the kind of the selected form (selector of the properties panel).
    pub(super) fn apply_form_kind_change(&mut self, kind: DFormKind, now: f64) {
        let Some(node) = self.designer_props.clone() else {
            return;
        };
        let Some(NodeTarget::Form { object, form }) = self.parse_node_target(&node) else {
            return;
        };
        let before = self.project.as_ref().map(|p| p.model.clone());
        let result = match self.project.as_mut() {
            Some(project) => editor::set_form_kind(project, &object, &form, kind),
            None => return,
        };
        match result {
            Ok(()) => self.refresh_project_view(),
            Err(e) => self.notify(format!("Не удалось изменить вид формы: {}", e), now),
        }
        self.record_undo_snapshot(before);
    }

    pub(super) fn handle_prop_action(&mut self, action: PropAction, now: f64) {
        let Some(node) = self.designer_props.clone() else {
            return;
        };
        let Some(target) = self.parse_node_target(&node) else {
            return;
        };
        let mut select: Option<String> = None;
        let mut result = Ok(());
        match (&action, &target) {
            (PropAction::AddAttribute, NodeTarget::Object(object)) => {
                let name = unique_name("Реквизит", &self.attribute_names(object, None));
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_attribute(
                        project,
                        object,
                        AttrDef::new(&name, &name, DType::String),
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:attr:{}", node, name));
                }
            }
            (
                PropAction::RemoveAttribute,
                NodeTarget::Attribute {
                    object,
                    section,
                    attribute,
                },
            ) => {
                if let Some(project) = self.project.as_mut() {
                    result = match section {
                        None => editor::remove_attribute(project, object, attribute),
                        Some(s) => editor::remove_tabular_attribute(project, object, s, attribute),
                    };
                }
                if result.is_ok() {
                    select = Some(match section {
                        None => format!("obj:{}", object_ref_name(object)),
                        Some(s) => format!("obj:{}:tab:{}", object_ref_name(object), s),
                    });
                }
            }
            (PropAction::RenameAttribute, NodeTarget::Attribute { attribute, .. }) => {
                self.designer_focus = Some((node.clone(), PropField::AttrName));
                self.designer_edit = attribute.clone();
                return;
            }
            (PropAction::AddTabular, NodeTarget::Object(object)) => {
                let name = unique_name("ТабличнаяЧасть", &self.section_names(object));
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_tabular_section(project, object, TabularDef::new(&name, &name));
                }
                if result.is_ok() {
                    select = Some(format!("{}:tab:{}", node, name));
                }
            }
            (PropAction::RemoveTabular, NodeTarget::Tabular { object, section }) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_tabular_section(project, object, section);
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}", object_ref_name(object)));
                }
            }
            (PropAction::RenameTabular, NodeTarget::Tabular { section, .. }) => {
                self.designer_focus = Some((node.clone(), PropField::TabName));
                self.designer_edit = section.clone();
                return;
            }
            (PropAction::AddTabularAttribute, NodeTarget::Tabular { object, section }) => {
                let name = unique_name("Реквизит", &self.attribute_names(object, Some(section)));
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_tabular_attribute(
                        project,
                        object,
                        section,
                        AttrDef::new(&name, &name, DType::String),
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:attr:{}", node, name));
                }
            }
            (PropAction::ApplyModule, _) => {
                let _ = self.try_commit_focus(now);
                return;
            }
            (
                PropAction::ToggleRequired,
                NodeTarget::Attribute {
                    object,
                    section,
                    attribute,
                },
            ) => {
                let required = self
                    .project
                    .as_ref()
                    .and_then(|p| dattr(&p.model, object, section.as_deref(), attribute))
                    .map(|a| a.required)
                    .unwrap_or(false);
                if let Some(project) = self.project.as_mut() {
                    result = match section {
                        None => editor::set_attribute_required(project, object, attribute, !required),
                        Some(s) => editor::set_tabular_attribute_required(
                            project,
                            object,
                            s,
                            attribute,
                            !required,
                        ),
                    };
                }
            }
            (PropAction::AddAttribute, NodeTarget::PreservedObject { name }) => {
                let existing: Vec<String> = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(name))
                    .and_then(|o| o.to_metadata_arc())
                    .map(|m| m.attributes.iter().map(|a| a.name.clone()).collect())
                    .unwrap_or_default();
                let attr_name = unique_name("Реквизит", &existing);
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_preserved_attribute(
                        project,
                        name,
                        AttrDef::new(&attr_name, &attr_name, DType::String),
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:attr:{}", node, attr_name));
                }
            }
            (
                PropAction::RemoveAttribute,
                NodeTarget::PreservedAttribute { object, attribute },
            ) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_preserved_attribute(project, object, attribute);
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}", object));
                }
            }
            (PropAction::RenameAttribute, NodeTarget::PreservedAttribute { attribute, .. }) => {
                self.designer_focus = Some((node.clone(), PropField::AttrName));
                self.designer_edit = attribute.clone();
                return;
            }
            (
                PropAction::ToggleRequired,
                NodeTarget::PreservedAttribute { object, attribute },
            ) => {
                let required = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(object))
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| {
                        m.attributes
                            .iter()
                            .find(|a| &a.name == attribute)
                            .map(|a| a.required)
                    })
                    .unwrap_or(false);
                if let Some(project) = self.project.as_mut() {
                    result = editor::set_preserved_attribute_required(
                        project, object, attribute, !required,
                    );
                }
                if result.is_ok() {
                    select = Some(node.clone());
                }
            }
            (PropAction::AddTabular, NodeTarget::PreservedObject { name }) => {
                let existing: Vec<String> = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(name))
                    .and_then(|o| o.to_metadata_arc())
                    .map(|m| {
                        m.tabular_sections
                            .iter()
                            .map(|s| s.name.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                let section_name = unique_name("ТабличнаяЧасть", &existing);
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_preserved_tabular_section(
                        project,
                        name,
                        TabularDef::new(&section_name, &section_name),
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:tab:{}", node, section_name));
                }
            }
            (
                PropAction::RemoveTabular,
                NodeTarget::PreservedTabular { object, section },
            ) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_preserved_tabular_section(project, object, section);
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}", object));
                }
            }
            (PropAction::RenameTabular, NodeTarget::PreservedTabular { section, .. }) => {
                self.designer_focus = Some((node.clone(), PropField::TabName));
                self.designer_edit = section.clone();
                return;
            }
            (
                PropAction::AddTabularAttribute,
                NodeTarget::PreservedTabular { object, section },
            ) => {
                let existing: Vec<String> = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(object))
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| {
                        m.tabular_sections
                            .iter()
                            .find(|s| &s.name == section)
                            .cloned()
                    })
                    .map(|s| {
                        s.attributes
                            .into_iter()
                            .map(|a| a.name)
                            .collect()
                    })
                    .unwrap_or_default();
                let attr_name = unique_name("Реквизит", &existing);
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_preserved_tabular_attribute(
                        project,
                        object,
                        section,
                        AttrDef::new(&attr_name, &attr_name, DType::String),
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:attr:{}", node, attr_name));
                }
            }
            (
                PropAction::RemoveAttribute,
                NodeTarget::PreservedTabularAttribute {
                    object,
                    section,
                    attribute,
                },
            ) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_preserved_tabular_attribute(
                        project, object, section, attribute,
                    );
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}:tab:{}", object, section));
                }
            }
            (
                PropAction::RenameAttribute,
                NodeTarget::PreservedTabularAttribute { attribute, .. },
            ) => {
                self.designer_focus = Some((node.clone(), PropField::AttrName));
                self.designer_edit = attribute.clone();
                return;
            }
            (
                PropAction::ToggleRequired,
                NodeTarget::PreservedTabularAttribute {
                    object,
                    section,
                    attribute,
                },
            ) => {
                let required = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(object))
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| {
                        m.tabular_sections
                            .iter()
                            .find(|s| &s.name == section)
                            .cloned()
                    })
                    .and_then(|ts| ts.attributes.into_iter().find(|a| &a.name == attribute))
                    .map(|a| a.required)
                    .unwrap_or(false);
                if let Some(project) = self.project.as_mut() {
                    result = editor::set_preserved_tabular_attribute_required(
                        project, object, section, attribute, !required,
                    );
                }
                if result.is_ok() {
                    select = Some(node.clone());
                }
            }
            (PropAction::AddForm, NodeTarget::Object(object)) => {
                let existing: Vec<String> = match (&self.project, object) {
                    (Some(p), ObjectRef::Catalog(n)) => p
                        .model
                        .catalog(n)
                        .map(|c| c.forms.iter().map(|f| f.name.clone()).collect())
                        .unwrap_or_default(),
                    (Some(p), ObjectRef::Document(n)) => p
                        .model
                        .document(n)
                        .map(|d| d.forms.iter().map(|f| f.name.clone()).collect())
                        .unwrap_or_default(),
                    _ => Vec::new(),
                };
                let form_name = unique_name("Форма", &existing);
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_form(
                        project,
                        object,
                        &form_name,
                        &form_name,
                        DFormKind::Item,
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:form:{}", node, form_name));
                }
            }
            (PropAction::AddForm, NodeTarget::PreservedObject { name }) => {
                let existing: Vec<String> = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(name))
                    .and_then(|o| o.to_metadata_arc())
                    .map(|m| m.forms.iter().map(|f| f.name.clone()).collect())
                    .unwrap_or_default();
                let form_name = unique_name("Форма", &existing);
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_preserved_form(project, name, &form_name);
                }
                if result.is_ok() {
                    select = Some(format!("{}:form:{}", node, form_name));
                }
            }
            (PropAction::RemoveForm, NodeTarget::Form { object, form }) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_form(project, object, form);
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}", object_ref_name(object)));
                }
            }
            (
                PropAction::RemoveForm,
                NodeTarget::PreservedForm { object, form },
            ) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_preserved_form(project, object, form);
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}", object));
                }
            }
            (PropAction::AddFormElement, NodeTarget::PreservedForm { object, form }) => {
                let existing: Vec<String> = self
                    .project
                    .as_ref()
                    .and_then(|p| p.model.preserved_object(object))
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| {
                        m.forms
                            .iter()
                            .find(|f| &f.name == form)
                            .cloned()
                    })
                    .and_then(|f| f.layout)
                    .map(|l| l.elements.into_iter().map(|e| e.name).collect())
                    .unwrap_or_default();
                let element_name = unique_name("Элемент", &existing);
                if let Some(project) = self.project.as_mut() {
                    result = editor::add_preserved_form_element(
                        project,
                        object,
                        form,
                        &element_name,
                        29,
                    );
                }
                if result.is_ok() {
                    select = Some(format!("{}:elem:{}", node, element_name));
                }
            }
            (
                PropAction::RemoveFormElement,
                NodeTarget::PreservedFormElement {
                    object,
                    form,
                    element,
                },
            ) => {
                if let Some(project) = self.project.as_mut() {
                    result = editor::remove_preserved_form_element(project, object, form, element);
                }
                if result.is_ok() {
                    select = Some(format!("obj:{}:form:{}", object, form));
                }
            }
            _ => {}
        }
        match result {
            Ok(()) => {
                self.refresh_project_view();
                if let Some(key) = select {
                    self.select_node(key);
                }
            }
            Err(e) => self.notify(format!("Не удалось изменить: {}", e), now),
        }
    }

    pub(super) fn handle_props_click(&mut self, hit: &PropsHit, pos: egui::Pos2, now: f64) {
        if hit.close.contains(pos) {
            self.designer_focus = None;
            self.designer_edit.clear();
            self.designer_type_menu = None;
            self.designer_kind_menu = None;
            self.designer_props = None;
            return;
        }
        if hit.editor_btn.contains(pos) {
            self.open_designer_editor();
            return;
        }
        if self.designer_kind_menu.is_some() {
            if let Some((_, kind)) = hit
                .kind_entries
                .iter()
                .find(|(r, _)| r.contains(pos))
                .map(|(r, k)| (*r, k.clone()))
            {
                self.designer_kind_menu = None;
                self.apply_form_kind_change(kind, now);
                return;
            }
            if !hit.kind_row.map(|r| r.contains(pos)).unwrap_or(false) {
                self.designer_kind_menu = None;
            } else {
                return;
            }
        }
        if hit.kind_row.map(|r| r.contains(pos)).unwrap_or(false) {
            self.designer_kind_menu = self.designer_props.clone();
            self.designer_type_menu = None;
            return;
        }
        if self.designer_type_menu.is_some() {
            if let Some((_, ty)) = hit
                .type_entries
                .iter()
                .find(|(r, _)| r.contains(pos))
                .map(|(r, t)| (*r, t.clone()))
            {
                self.designer_type_menu = None;
                self.apply_type_change(ty, now);
                return;
            }
            if !hit.type_row.map(|r| r.contains(pos)).unwrap_or(false) {
                self.designer_type_menu = None;
            } else {
                return;
            }
        }
        if hit.type_row.map(|r| r.contains(pos)).unwrap_or(false) {
            self.designer_type_menu = self.designer_props.clone();
            self.designer_kind_menu = None;
            return;
        }
        if let Some((_, action)) = hit
            .actions
            .iter()
            .find(|(r, _)| r.contains(pos))
            .map(|(r, a)| (*r, a.clone()))
        {
            if self.try_commit_focus(now) {
                let before = self.project.as_ref().map(|p| p.model.clone());
                self.handle_prop_action(action, now);
                self.record_undo_snapshot(before);
            }
            return;
        }
        if let Some((_, key)) = hit
            .nodes
            .iter()
            .find(|(r, _)| r.contains(pos))
            .map(|(r, k)| (*r, k.clone()))
        {
            if self.try_commit_focus(now) {
                self.select_node(key);
            }
            return;
        }
        if let Some((_, field, value)) = hit
            .fields
            .iter()
            .find(|(r, _, _)| r.contains(pos))
            .map(|(r, f, v)| (*r, *f, v.clone()))
        {
            let key = self.designer_props.clone().unwrap_or_default();
            let same = self
                .designer_focus
                .as_ref()
                .map(|(k, f)| *k == key && *f == field)
                .unwrap_or(false);
            if !same {
                if !self.try_commit_focus(now) {
                    return;
                }
                self.designer_focus = Some((key, field));
                self.designer_edit = value;
            }
            return;
        }
        let _ = self.try_commit_focus(now);
    }
}
