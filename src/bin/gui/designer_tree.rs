use super::*;

impl App {
    /// Cheap signature of everything that influences the tree rows: search
    /// text, expanded keys and the visible configuration/model content.
    pub(super) fn tree_rows_signature(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let cfg = &self.session.db.config;
        cfg.name.hash(&mut h);
        cfg.synonym.hash(&mut h);
        cfg.objects.len().hash(&mut h);
        cfg.subsystem_defs.len().hash(&mut h);
        cfg.metadata_refs.len().hash(&mut h);
        for o in &cfg.objects {
            o.name.hash(&mut h);
            o.synonym.hash(&mut h);
            std::mem::discriminant(&o.kind).hash(&mut h);
            o.attributes.len().hash(&mut h);
            o.tabular_sections.len().hash(&mut h);
            o.forms.len().hash(&mut h);
            for a in &o.attributes {
                a.name.hash(&mut h);
            }
            for t in &o.tabular_sections {
                t.name.hash(&mut h);
                t.attributes.len().hash(&mut h);
            }
            for f in &o.forms {
                f.name.hash(&mut h);
            }
        }
        if let Some(project) = self.project.as_ref() {
            let m = &project.model;
            for c in &m.catalogs {
                for f in &c.forms {
                    f.name.hash(&mut h);
                    for e in &f.elements {
                        e.name.hash(&mut h);
                    }
                }
            }
            for d in &m.documents {
                for f in &d.forms {
                    f.name.hash(&mut h);
                    for e in &f.elements {
                        e.name.hash(&mut h);
                    }
                }
            }
        }
        let mut ex: Vec<&str> = self.designer_expanded.iter().map(String::as_str).collect();
        ex.sort_unstable();
        ex.hash(&mut h);
        h.finish()
    }


    /// Cached tree rows: recomputed only when the expansion, search or model
    /// signature changes, returned as a cheap shared `Rc` so draw calls do not
    /// rebuild or clone the list on every frame.
    pub(super) fn designer_rows_cached(&mut self) -> std::rc::Rc<Vec<DRow>> {
        let sig = self.tree_rows_signature();
        let query = self.designer_search.trim().to_lowercase();
        if sig != self.tree_cache_sig || query != self.tree_cache_query {
            self.tree_cache = std::rc::Rc::new(self.designer_rows());
            self.tree_cache_sig = sig;
            self.tree_cache_query = query;
        }
        self.tree_cache.clone()
    }

    // Tree rows of the running configuration, filtered by the expand state.

    pub(super) fn designer_rows(&self) -> Vec<DRow> {
        let cfg = &self.session.db.config;
        let ex = &self.designer_expanded;
        let model = self.project.as_ref().map(|p| &p.model);
        let mut rows = Vec::new();
        let root_label = if cfg.synonym.is_empty() {
            cfg.name.clone()
        } else {
            cfg.synonym.clone()
        };
        rows.push(DRow {
            key: "root".into(),
            label: root_label,
            level: 0,
            icon: TreeIcon::Root,
            expandable: true,
            expanded: ex.contains("root"),
        });
        if !ex.contains("root") {
            return rows;
        }
        let query = self.designer_search.trim().to_lowercase();
        // «Общие» branch (real 1C configuration tree): subsystems and the
        // common metadata categories.
        let common_expanded = ex.contains("common");
        rows.push(DRow {
            key: "common".into(),
            label: "Общие".into(),
            level: 1,
            icon: TreeIcon::Common,
            expandable: true,
            expanded: common_expanded,
        });
        if common_expanded {
            const COMMON_CATS: [(&str, &str, TreeIcon, bool); 27] = [
                ("Подсистемы", "subsystems", TreeIcon::Common, true),
                ("Общие модули", "common_modules", TreeIcon::DataProcs, true),
                ("Параметры сеанса", "session_params", TreeIcon::Attr, false),
                ("Роли", "roles", TreeIcon::ObjDocument, true),
                ("Общие реквизиты", "common_attrs", TreeIcon::Attr, false),
                ("Планы обмена", "exchange_plans", TreeIcon::DataProcs, false),
                ("Критерии отбора", "filter_criteria", TreeIcon::Attr, false),
                ("Подписки на события", "event_subscriptions", TreeIcon::Attr, false),
                ("Регламентные задания", "scheduled_jobs", TreeIcon::Reports, false),
                ("Боты", "bots", TreeIcon::DataProcs, false),
                ("Функциональные опции", "functional_options", TreeIcon::Attr, true),
                ("Параметры функциональных опций", "functional_option_params", TreeIcon::Attr, false),
                ("Определяемые типы", "defined_types", TreeIcon::Attr, false),
                ("Хранилища настроек", "settings_storages", TreeIcon::DataProcs, false),
                ("Общие команды", "common_commands", TreeIcon::Commands, false),
                ("Группы команд", "command_groups", TreeIcon::Commands, false),
                ("Общие формы", "common_forms", TreeIcon::Forms, false),
                ("Общие макеты", "common_templates", TreeIcon::Templates, false),
                ("Общие картинки", "common_pictures", TreeIcon::Templates, false),
                ("XDTO-пакеты", "xdto_packages", TreeIcon::Templates, false),
                ("Web-сервисы", "web_services", TreeIcon::DataProcs, false),
                ("HTTP-сервисы", "http_services", TreeIcon::DataProcs, false),
                ("WS-ссылки", "ws_links", TreeIcon::DataProcs, false),
                ("Сервисы интеграции", "integration_services", TreeIcon::DataProcs, false),
                ("Элементы стиля", "style_items", TreeIcon::Attr, false),
                ("Стили", "styles", TreeIcon::Templates, false),
                ("Языки", "languages", TreeIcon::Forms, false),
            ];
            for (label, slug, icon, expandable) in COMMON_CATS {
                let key = format!("common:{}", slug);
                rows.push(DRow {
                    key: key.clone(),
                    label: label.into(),
                    level: 2,
                    icon,
                    expandable,
                    expanded: ex.contains(&key),
                });
                if ex.contains(&key) {
                    match slug {
                        "subsystems" => push_subsystem_rows(&mut rows, cfg, 3, ex, &query),
                        // Metadata classes decoded from the CONFIG store:
                        // 12 — общие модули, 6 — роли, 2 — функциональные
                        // опции (templates share raw class 2 but are indexed
                        // under the synthetic class 102 by the loader).
                        "common_modules" => {
                            push_metadata_ref_rows(&mut rows, cfg, 12, &key, icon, 3, &query)
                        }
                        "roles" => {
                            push_metadata_ref_rows(&mut rows, cfg, 6, &key, icon, 3, &query)
                        }
                        "functional_options" => {
                            push_metadata_ref_rows(&mut rows, cfg, 2, &key, icon, 3, &query)
                        }
                        _ => {}
                    }
                }
            }
        }
        // Fixed 1C order of configuration branches; empty branches are hidden.
        let kinds = [
            ObjectKind::Catalog,
            ObjectKind::Document,
            ObjectKind::DocumentJournal,
            ObjectKind::Enumeration,
            ObjectKind::AccumulationRegister,
            ObjectKind::InformationRegister,
            ObjectKind::BusinessProcess,
            ObjectKind::Task,
            ObjectKind::Report,
            ObjectKind::DataProcessor,
            ObjectKind::Constant,
            ObjectKind::ChartOfCharacteristicTypes,
            ObjectKind::ChartOfAccounts,
            ObjectKind::ChartOfCalculationTypes,
            ObjectKind::AccountingRegister,
            ObjectKind::CalculationRegister,
            ObjectKind::ExchangePlan,
            ObjectKind::FilterCriterion,
            ObjectKind::Sequence,
            ObjectKind::ExternalDataSource,
        ];
        // Tree search: when the search box has text, show only matching
        // objects (by name or synonym) with their configuration branches open.
        let searching = !query.is_empty();
        for kind in &kinds {
            let objs: Vec<&MetadataObject> = cfg
                .objects
                .iter()
                .filter(|o| &o.kind == kind)
                .filter(|o| {
                    !searching
                        || o.name.to_lowercase().contains(&query)
                        || o.synonym.to_lowercase().contains(&query)
                })
                .collect();
            if objs.is_empty() {
                continue;
            }
            let branch = object_kind_branch(kind);
            let fkey = format!("folder:{}", branch);
            let folder_expanded = if searching { true } else { ex.contains(&fkey) };
            rows.push(DRow {
                key: fkey.clone(),
                label: branch.into(),
                level: 1,
                icon: TreeIcon::for_branch(kind),
                expandable: true,
                expanded: folder_expanded,
            });
            if !folder_expanded {
                continue;
            }
            for obj in objs {
                push_object_rows(&mut rows, obj, 2, ex, model);
            }
        }
        rows
    }

    // Read-only property rows for a tree node key.

    pub(super) fn designer_props_lines_meta(&self, key: &str) -> Vec<PLine> {
        let cfg: &Configuration = &self.session.db.config;
        let mut out = Vec::new();
        if key == "root" {
            out.push(PLine::Section("Конфигурация".into()));
            out.push(PLine::Pair("Имя".into(), cfg.name.clone()));
            out.push(PLine::Pair("Синоним".into(), cfg.synonym.clone()));
            out.push(PLine::Pair("Версия".into(), cfg.version.clone()));
            out.push(PLine::Pair("Объектов".into(), cfg.objects.len().to_string()));
            if !cfg.subsystems.is_empty() {
                out.push(PLine::Section("Подсистемы".into()));
                for s in &cfg.subsystems {
                    out.push(PLine::Note(s.clone()));
                }
            }
            return out;
        }
        if let Some(branch) = key.strip_prefix("folder:") {
            let n = cfg
                .objects
                .iter()
                .filter(|o| object_kind_branch(&o.kind) == branch)
                .count();
            out.push(PLine::Section("Ветка дерева".into()));
            out.push(PLine::Pair("Вид".into(), branch.to_string()));
            out.push(PLine::Pair("Объектов".into(), n.to_string()));
            return out;
        }
        let parts: Vec<&str> = key.split(':').collect();
        if parts.first() != Some(&"obj") || parts.len() < 2 {
            return out;
        }
        let Some(obj) = cfg.object(parts[1]) else {
            return out;
        };
        match parts.get(2).copied() {
            None => {
                out.push(PLine::Section("Объект".into()));
                out.push(PLine::Pair("Имя".into(), obj.name.clone()));
                out.push(PLine::Pair("Синоним".into(), obj.synonym.clone()));
                out.push(PLine::Pair("Вид".into(), object_kind_label(&obj.kind).into()));
                if obj.posting {
                    out.push(PLine::Pair("Проведение".into(), "Да".into()));
                }
                if obj.number_length > 0 {
                    out.push(PLine::Pair("Длина номера".into(), obj.number_length.to_string()));
                    out.push(PLine::Pair(
                        "Автонумерация".into(),
                        if obj.number_auto { "Да" } else { "Нет" }.into(),
                    ));
                }
                if obj.periodic {
                    out.push(PLine::Pair("Периодический".into(), "Да".into()));
                }
                out.push(PLine::Pair(
                    "Модуль".into(),
                    if obj.module.is_empty() {
                        "нет".into()
                    } else {
                        format!("{} симв.", obj.module.chars().count())
                    },
                ));
                if !obj.attributes.is_empty() {
                    out.push(PLine::Section("Реквизиты".into()));
                    for a in &obj.attributes {
                        out.push(PLine::Pair(a.name.clone(), type_name(&a.ty)));
                    }
                }
                if !obj.tabular_sections.is_empty() {
                    out.push(PLine::Section("Табличные части".into()));
                    for ts in &obj.tabular_sections {
                        out.push(PLine::Pair(
                            ts.name.clone(),
                            format!("{} реквизит(ов)", ts.attributes.len()),
                        ));
                    }
                }
                if !obj.forms.is_empty() {
                    out.push(PLine::Section("Формы".into()));
                    for f in &obj.forms {
                        out.push(PLine::Pair(f.name.clone(), form_kind_label(f.kind).into()));
                    }
                }
            }
            Some("attrs") => {
                out.push(PLine::Section("Реквизиты".into()));
                for a in &obj.attributes {
                    out.push(PLine::Pair(a.name.clone(), type_name(&a.ty)));
                }
            }
            Some("attr") => {
                if let Some(a) = parts.get(3).and_then(|n| obj.attribute(n)) {
                    push_attribute_lines(&mut out, a);
                }
            }
            Some("tabs") => {
                out.push(PLine::Section("Табличные части".into()));
                for ts in &obj.tabular_sections {
                    out.push(PLine::Pair(
                        ts.name.clone(),
                        format!("{} реквизит(ов)", ts.attributes.len()),
                    ));
                }
            }
            Some("tab") => {
                if let Some(ts) = parts.get(3).and_then(|n| obj.tabular_section(n)) {
                    if parts.get(4) == Some(&"attr") {
                        if let Some(a) = parts.get(5).and_then(|n| ts.attribute(n)) {
                            push_attribute_lines(&mut out, a);
                        }
                    } else {
                        out.push(PLine::Section("Табличная часть".into()));
                        out.push(PLine::Pair("Имя".into(), ts.name.clone()));
                        out.push(PLine::Pair("Синоним".into(), ts.synonym.clone()));
                        if !ts.attributes.is_empty() {
                            out.push(PLine::Section("Реквизиты".into()));
                            for a in &ts.attributes {
                                out.push(PLine::Pair(a.name.clone(), type_name(&a.ty)));
                            }
                        }
                    }
                }
            }
            Some("forms") => {
                out.push(PLine::Section("Формы".into()));
                for f in &obj.forms {
                    out.push(PLine::Pair(f.name.clone(), form_kind_label(f.kind).into()));
                }
            }
            Some("form") => {
                if let Some(f) = parts.get(3).and_then(|n| obj.forms.iter().find(|f| &f.name == n)) {
                    out.push(PLine::Section("Форма".into()));
                    out.push(PLine::Pair("Имя".into(), f.name.clone()));
                    out.push(PLine::Pair("Вид".into(), form_kind_label(f.kind).into()));
                }
            }
            _ => {}
        }
        out
    }

    // ---- editable properties ----------------------------------------------


    /// Catalog/document reference of a name in the project model.
    pub(super) fn project_object_ref(&self, name: &str) -> Option<ObjectRef> {
        let project = self.project.as_ref()?;
        if project.model.catalog(name).is_some() {
            Some(ObjectRef::catalog(name))
        } else if project.model.document(name).is_some() {
            Some(ObjectRef::document(name))
        } else {
            None
        }
    }


    /// Resolve a properties tree key to an editable node, if the model has it.
    pub(super) fn parse_node_target(&self, key: &str) -> Option<NodeTarget> {
        let parts: Vec<&str> = key.split(':').collect();
        if parts.first() != Some(&"obj") || parts.len() < 2 {
            return None;
        }
        let is_preserved = self
            .project
            .as_ref()
            .map(|p| {
                p.model
                    .preserved_objects
                    .iter()
                    .any(|o| o.name == parts[1])
            })
            .unwrap_or(false);
        if self.project_object_ref(parts[1]).is_none() && is_preserved {
            if parts.len() == 2 {
                return Some(NodeTarget::PreservedObject {
                    name: parts[1].to_string(),
                });
            }
            if parts.get(2) == Some(&"attr") && parts.len() >= 4 {
                return Some(NodeTarget::PreservedAttribute {
                    object: parts[1].to_string(),
                    attribute: parts[3].to_string(),
                });
            }
            if parts.get(2) == Some(&"tab") && parts.len() >= 4 {
                let object = parts[1].to_string();
                let section = parts[3].to_string();
                if parts.get(4) == Some(&"attr") && parts.len() >= 6 {
                    return Some(NodeTarget::PreservedTabularAttribute {
                        object,
                        section,
                        attribute: parts[5].to_string(),
                    });
                }
                return Some(NodeTarget::PreservedTabular { object, section });
            }
            if parts.get(2) == Some(&"form") && parts.len() >= 4 {
                if parts.get(4) == Some(&"elem") && parts.len() >= 6 {
                    return Some(NodeTarget::PreservedFormElement {
                        object: parts[1].to_string(),
                        form: parts[3].to_string(),
                        element: parts[5].to_string(),
                    });
                }
                return Some(NodeTarget::PreservedForm {
                    object: parts[1].to_string(),
                    form: parts[3].to_string(),
                });
            }
            return None;
        }
        let object = self.project_object_ref(parts[1])?;
        match parts.get(2).copied() {
            None => Some(NodeTarget::Object(object)),
            Some("attr") if parts.len() >= 4 => Some(NodeTarget::Attribute {
                object,
                section: None,
                attribute: parts[3].to_string(),
            }),
            Some("tab") if parts.len() >= 4 => {
                let section = parts[3].to_string();
                if parts.get(4) == Some(&"attr") && parts.len() >= 6 {
                    Some(NodeTarget::Attribute {
                        object,
                        section: Some(section),
                        attribute: parts[5].to_string(),
                    })
                } else {
                    Some(NodeTarget::Tabular { object, section })
                }
            }
            Some("form") if parts.len() >= 4 => {
                let form = parts[3].to_string();
                if parts.get(4) == Some(&"elem") && parts.len() >= 6 {
                    Some(NodeTarget::FormElement {
                        object,
                        form,
                        element: parts[5].to_string(),
                    })
                } else {
                    Some(NodeTarget::Form { object, form })
                }
            }
            _ => None,
        }
    }


    /// Editable rows for model nodes, read-only rows otherwise.
    pub(super) fn designer_props_lines(&self, key: &str) -> Vec<PLine> {
        match self.parse_node_target(key) {
            Some(target) => self.model_props_lines(key, &target),
            None => self.designer_props_lines_meta(key),
        }
    }

    pub(super) fn model_props_lines(&self, key: &str, target: &NodeTarget) -> Vec<PLine> {
        let Some(project) = self.project.as_ref() else {
            return Vec::new();
        };
        let model = &project.model;
        let mut out = Vec::new();
        match target {
            NodeTarget::Object(object) => {
                let (name, synonym, module, attributes, sections, forms) = match object {
                    ObjectRef::Catalog(n) => match model.catalog(n) {
                        Some(c) => (
                            &c.name,
                            &c.synonym,
                            &c.module,
                            &c.attributes,
                            &c.tabular_sections,
                            &c.forms,
                        ),
                        None => return Vec::new(),
                    },
                    ObjectRef::Document(n) => match model.document(n) {
                        Some(d) => (
                            &d.name,
                            &d.synonym,
                            &d.module,
                            &d.attributes,
                            &d.tabular_sections,
                            &d.forms,
                        ),
                        None => return Vec::new(),
                    },
                };
                out.push(PLine::Section("Объект".into()));
                out.push(PLine::Pair("Имя".into(), name.clone()));
                out.push(PLine::Edit {
                    field: PropField::ObjectSynonym,
                    label: "Синоним".into(),
                    value: synonym.clone(),
                });
                out.push(PLine::Section("Реквизиты".into()));
                out.push(PLine::Buttons(vec![(
                    PropAction::AddAttribute,
                    "Добавить".into(),
                )]));
                for a in attributes {
                    out.push(PLine::Item {
                        key: format!("{}:attr:{}", key, a.name),
                        label: a.name.clone(),
                        value: dtype_name(&a.ty),
                    });
                }
                out.push(PLine::Section("Табличные части".into()));
                out.push(PLine::Buttons(vec![(PropAction::AddTabular, "Добавить".into())]));
                for s in sections {
                    out.push(PLine::Item {
                        key: format!("{}:tab:{}", key, s.name),
                        label: s.name.clone(),
                        value: format!("{} реквизит(ов)", s.attributes.len()),
                    });
                }
                out.push(PLine::Section("Формы".into()));
                out.push(PLine::Buttons(vec![(
                    PropAction::AddForm,
                    "Добавить".into(),
                )]));
                for f in forms {
                    out.push(PLine::Item {
                        key: format!("{}:form:{}", key, f.name),
                        label: f.name.clone(),
                        value: dform_kind_label(&f.kind),
                    });
                }
                out.push(PLine::Section("Модуль объекта".into()));
                out.push(PLine::Module {
                    field: PropField::ObjectModule,
                    label: String::new(),
                    text: module.clone(),
                });
                out.push(PLine::Note(
                    "Enter - перенос строки, Ctrl+Enter - применить".into(),
                ));
                out.push(PLine::Buttons(vec![(
                    PropAction::ApplyModule,
                    "Применить".into(),
                )]));
            }
            NodeTarget::Attribute {
                object,
                section,
                attribute,
            } => {
                let Some(attr) = dattr(model, object, section.as_deref(), attribute) else {
                    return Vec::new();
                };
                out.push(PLine::Section(
                    if section.is_some() {
                        "Реквизит табличной части"
                    } else {
                        "Реквизит"
                    }
                    .into(),
                ));
                out.push(PLine::Edit {
                    field: PropField::AttrName,
                    label: "Имя".into(),
                    value: attr.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::AttrSynonym,
                    label: "Синоним".into(),
                    value: attr.synonym.clone(),
                });
                out.push(PLine::Type {
                    label: "Тип".into(),
                    value: dtype_name(&attr.ty),
                });
                out.push(PLine::Check {
                    label: "Обязательный".into(),
                    checked: attr.required,
                });
                out.push(PLine::Buttons(vec![
                    (PropAction::RemoveAttribute, "Удалить".into()),
                    (PropAction::RenameAttribute, "Переименовать".into()),
                ]));
            }
            NodeTarget::Tabular { object, section } => {
                let Some(ts) = dsection(model, object, section) else {
                    return Vec::new();
                };
                out.push(PLine::Section("Табличная часть".into()));
                out.push(PLine::Edit {
                    field: PropField::TabName,
                    label: "Имя".into(),
                    value: ts.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::TabSynonym,
                    label: "Синоним".into(),
                    value: ts.synonym.clone(),
                });
                out.push(PLine::Section("Реквизиты".into()));
                out.push(PLine::Buttons(vec![(
                    PropAction::AddTabularAttribute,
                    "Добавить".into(),
                )]));
                for a in &ts.attributes {
                    out.push(PLine::Item {
                        key: format!("{}:attr:{}", key, a.name),
                        label: a.name.clone(),
                        value: dtype_name(&a.ty),
                    });
                }
                out.push(PLine::Buttons(vec![
                    (PropAction::RemoveTabular, "Удалить табличную часть".into()),
                    (PropAction::RenameTabular, "Переименовать".into()),
                ]));
            }
            NodeTarget::Form { object, form } => {
                let Some(f) = dform(model, object, form) else {
                    return Vec::new();
                };
                out.push(PLine::Section("Форма".into()));
                out.push(PLine::Edit {
                    field: PropField::FormName,
                    label: "Имя".into(),
                    value: f.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::FormSynonym,
                    label: "Синоним".into(),
                    value: f.synonym.clone(),
                });
                out.push(PLine::Choice {
                    label: "Вид".into(),
                    value: dform_kind_label(&f.kind),
                });
                out.push(PLine::Section("Модуль формы".into()));
                out.push(PLine::Module {
                    field: PropField::FormModule,
                    label: String::new(),
                    text: f.module.clone(),
                });
                out.push(PLine::Note(
                    "Enter - перенос строки, Ctrl+Enter - применить".into(),
                ));
                out.push(PLine::Buttons(vec![
                    (PropAction::ApplyModule, "Применить".into()),
                    (PropAction::RemoveForm, "Удалить форму".into()),
                ]));
            }
            NodeTarget::FormElement {
                object,
                form,
                element,
            } => {
                let Some(e) = dform(model, object, form)
                    .and_then(|f| f.elements.iter().find(|e| &e.name == element))
                else {
                    return Vec::new();
                };
                out.push(PLine::Section("Элемент формы".into()));
                out.push(PLine::Edit {
                    field: PropField::FormElementName,
                    label: "Имя".into(),
                    value: e.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::FormElementKind,
                    label: "Вид".into(),
                    value: e.kind.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::FormElementDataPath,
                    label: "Данные".into(),
                    value: e.data_path.clone().unwrap_or_default(),
                });
                out.push(PLine::Edit {
                    field: PropField::FormElementTitle,
                    label: "Заголовок".into(),
                    value: e.title.clone().unwrap_or_default(),
                });
                out.push(PLine::Pair("Форма".into(), form.clone()));
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
            NodeTarget::PreservedObject { name } => {
                let Some(preserved) = model
                    .preserved_objects
                    .iter()
                    .find(|o| &o.name == name)
                else {
                    return Vec::new();
                };
                out.push(PLine::Section("Объект".into()));
                out.push(PLine::Pair("Имя".into(), preserved.name.clone()));
                out.push(PLine::Edit {
                    field: PropField::ObjectSynonym,
                    label: "Синоним".into(),
                    value: preserved.synonym.clone(),
                });
                out.push(PLine::Pair(
                    "Вид".into(),
                    object_kind_label(&preserved.kind).into(),
                ));
                if let Some(meta) = preserved.to_metadata_arc() {
                    out.push(PLine::Section("Реквизиты".into()));
                    out.push(PLine::Buttons(vec![(
                        PropAction::AddAttribute,
                        "Добавить".into(),
                    )]));
                    for attribute in &meta.attributes {
                        out.push(PLine::Item {
                            key: format!("{}:attr:{}", key, attribute.name),
                            label: attribute.name.clone(),
                            value: type_name(&attribute.ty),
                        });
                    }
                    out.push(PLine::Section("Табличные части".into()));
                    out.push(PLine::Buttons(vec![(
                        PropAction::AddTabular,
                        "Добавить".into(),
                    )]));
                    for section in &meta.tabular_sections {
                        out.push(PLine::Item {
                            key: format!("{}:tab:{}", key, section.name),
                            label: section.name.clone(),
                            value: format!("{} реквизит(ов)", section.attributes.len()),
                        });
                    }
                    out.push(PLine::Section("Формы".into()));
                    out.push(PLine::Buttons(vec![(
                        PropAction::AddForm,
                        "Добавить".into(),
                    )]));
                    for form in &meta.forms {
                        out.push(PLine::Item {
                            key: format!("{}:form:{}", key, form.name),
                            label: form.name.clone(),
                            value: form_kind_label(form.kind).into(),
                        });
                    }
                    out.push(PLine::Section("Модуль объекта".into()));
                    out.push(PLine::Module {
                        field: PropField::ObjectModule,
                        label: String::new(),
                        text: meta.module.clone(),
                    });
                    out.push(PLine::Note(
                        "Enter - перенос строки, Ctrl+Enter - применить".into(),
                    ));
                    out.push(PLine::Buttons(vec![(
                        PropAction::ApplyModule,
                        "Применить".into(),
                    )]));
                }
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
            NodeTarget::PreservedAttribute { object, attribute } => {
                let Some(meta) = model
                    .preserved_objects
                    .iter()
                    .find(|o| &o.name == object)
                    .and_then(|o| o.to_metadata_arc())
                else {
                    return Vec::new();
                };
                let Some(attr) = meta
                    .attributes
                    .iter()
                    .find(|a| &a.name == attribute)
                else {
                    return Vec::new();
                };
                out.push(PLine::Section("Реквизит".into()));
                out.push(PLine::Edit {
                    field: PropField::AttrName,
                    label: "Имя".into(),
                    value: attr.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::AttrSynonym,
                    label: "Синоним".into(),
                    value: attr.synonym.clone(),
                });
                out.push(PLine::Type {
                    label: "Тип".into(),
                    value: type_name(&attr.ty),
                });
                out.push(PLine::Pair(
                    "Обязательный".into(),
                    if attr.required { "Да" } else { "Нет" }.into(),
                ));
                out.push(PLine::Buttons(vec![
                    (PropAction::RemoveAttribute, "Удалить".into()),
                    (PropAction::RenameAttribute, "Переименовать".into()),
                    (
                        PropAction::ToggleRequired,
                        if attr.required {
                            "Снять обязательный".into()
                        } else {
                            "Сделать обязательным".into()
                        },
                    ),
                ]));
                out.push(PLine::Pair("Объект".into(), object.clone()));
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
            NodeTarget::PreservedTabular { object, section } => {
                let Some(ts) = model
                    .preserved_objects
                    .iter()
                    .find(|o| &o.name == object)
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| m.tabular_sections.iter().find(|s| &s.name == section).cloned())
                else {
                    return Vec::new();
                };
                out.push(PLine::Section("Табличная часть".into()));
                out.push(PLine::Edit {
                    field: PropField::TabName,
                    label: "Имя".into(),
                    value: ts.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::TabSynonym,
                    label: "Синоним".into(),
                    value: ts.synonym.clone(),
                });
                out.push(PLine::Section("Реквизиты".into()));
                out.push(PLine::Buttons(vec![(
                    PropAction::AddTabularAttribute,
                    "Добавить".into(),
                )]));
                for attribute in &ts.attributes {
                    out.push(PLine::Item {
                        key: format!("{}:attr:{}", key, attribute.name),
                        label: attribute.name.clone(),
                        value: type_name(&attribute.ty),
                    });
                }
                out.push(PLine::Buttons(vec![
                    (PropAction::RemoveTabular, "Удалить табличную часть".into()),
                    (PropAction::RenameTabular, "Переименовать".into()),
                ]));
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
            NodeTarget::PreservedTabularAttribute {
                object,
                section,
                attribute,
            } => {
                let Some(attr) = model
                    .preserved_objects
                    .iter()
                    .find(|o| &o.name == object)
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| {
                        m.tabular_sections
                            .iter()
                            .find(|s| &s.name == section)
                            .cloned()
                    })
                    .and_then(|ts| ts.attributes.into_iter().find(|a| &a.name == attribute))
                else {
                    return Vec::new();
                };
                out.push(PLine::Section("Реквизит табличной части".into()));
                out.push(PLine::Edit {
                    field: PropField::AttrName,
                    label: "Имя".into(),
                    value: attr.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::AttrSynonym,
                    label: "Синоним".into(),
                    value: attr.synonym.clone(),
                });
                out.push(PLine::Type {
                    label: "Тип".into(),
                    value: type_name(&attr.ty),
                });
                out.push(PLine::Pair(
                    "Обязательный".into(),
                    if attr.required { "Да" } else { "Нет" }.into(),
                ));
                out.push(PLine::Buttons(vec![
                    (PropAction::RemoveAttribute, "Удалить".into()),
                    (PropAction::RenameAttribute, "Переименовать".into()),
                    (
                        PropAction::ToggleRequired,
                        if attr.required {
                            "Снять обязательный".into()
                        } else {
                            "Сделать обязательным".into()
                        },
                    ),
                ]));
                out.push(PLine::Pair("Табличная часть".into(), section.clone()));
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
            NodeTarget::PreservedForm { object, form } => {
                let Some(meta) = model
                    .preserved_objects
                    .iter()
                    .find(|o| &o.name == object)
                    .and_then(|o| o.to_metadata_arc())
                else {
                    return Vec::new();
                };
                let Some(f) = meta.forms.iter().find(|f| &f.name == form) else {
                    return Vec::new();
                };
                out.push(PLine::Section("Форма".into()));
                out.push(PLine::Edit {
                    field: PropField::FormName,
                    label: "Имя".into(),
                    value: f.name.clone(),
                });
                out.push(PLine::Pair(
                    "Вид".into(),
                    form_kind_label(f.kind).into(),
                ));
                if let Some(layout) = &f.layout {
                    out.push(PLine::Pair(
                        "Макет".into(),
                        format!(
                            "{} элем., {} событий",
                            layout.elements.len(),
                            layout.events.len()
                        ),
                    ));
                }
                out.push(PLine::Section("Элементы макета".into()));
                out.push(PLine::Buttons(vec![(
                    PropAction::AddFormElement,
                    "Добавить".into(),
                )]));
                if let Some(layout) = &f.layout {
                    for element in &layout.elements {
                        out.push(PLine::Item {
                            key: format!("{}:elem:{}", key, element.name),
                            label: element.name.clone(),
                            value: format!("тег {}", element.tag),
                        });
                    }
                }
                out.push(PLine::Section("Модуль формы".into()));
                out.push(PLine::Module {
                    field: PropField::FormModule,
                    label: String::new(),
                    text: f.module.clone(),
                });
                out.push(PLine::Note(
                    "Enter - перенос строки, Ctrl+Enter - применить".into(),
                ));
                out.push(PLine::Buttons(vec![
                    (PropAction::ApplyModule, "Применить".into()),
                    (PropAction::RemoveForm, "Удалить форму".into()),
                ]));
                out.push(PLine::Pair("Объект".into(), object.clone()));
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
            NodeTarget::PreservedFormElement {
                object,
                form,
                element,
            } => {
                let Some(elem) = model
                    .preserved_objects
                    .iter()
                    .find(|o| &o.name == object)
                    .and_then(|o| o.to_metadata_arc())
                    .and_then(|m| {
                        m.forms
                            .iter()
                            .find(|f| &f.name == form)
                            .cloned()
                    })
                    .and_then(|f| f.layout)
                    .and_then(|l| {
                        l.elements
                            .into_iter()
                            .find(|e| &e.name == element)
                    })
                else {
                    return Vec::new();
                };
                out.push(PLine::Section("Элемент формы".into()));
                out.push(PLine::Edit {
                    field: PropField::FormElementName,
                    label: "Имя".into(),
                    value: elem.name.clone(),
                });
                out.push(PLine::Edit {
                    field: PropField::FormElementKind,
                    label: "Тег макета".into(),
                    value: elem.tag.to_string(),
                });
                if let Some((x, y, w, h)) = elem.geometry {
                    out.push(PLine::Pair(
                        "Геометрия".into(),
                        format!("{:.0},{:.0} {:.0}x{:.0}", x, y, w, h),
                    ));
                }
                if let Some(parent) = elem.parent {
                    out.push(PLine::Pair("Родитель".into(), format!("#{}", parent)));
                }
                out.push(PLine::Buttons(vec![(
                    PropAction::RemoveFormElement,
                    "Удалить элемент".into(),
                )]));
                out.push(PLine::Pair("Форма".into(), form.clone()));
                out.push(PLine::Pair("Объект".into(), object.clone()));
                if let Some((node, message)) = &self.designer_warning {
                    if node == key {
                        out.push(PLine::Warning(message.clone()));
                    }
                }
            }
        }
        out
    }

    pub(super) fn attribute_names(&self, object: &ObjectRef, section: Option<&str>) -> Vec<String> {
        let Some(project) = self.project.as_ref() else {
            return Vec::new();
        };
        let attrs = match (section, object) {
            (None, ObjectRef::Catalog(n)) => project.model.catalog(n).map(|c| &c.attributes),
            (None, ObjectRef::Document(n)) => project.model.document(n).map(|d| &d.attributes),
            (Some(s), ObjectRef::Catalog(n)) => project
                .model
                .catalog(n)
                .and_then(|c| c.tabular_sections.iter().find(|t| t.name == s))
                .map(|t| &t.attributes),
            (Some(s), ObjectRef::Document(n)) => project
                .model
                .document(n)
                .and_then(|d| d.tabular_sections.iter().find(|t| t.name == s))
                .map(|t| &t.attributes),
        };
        attrs
            .map(|a| a.iter().map(|x| x.name.clone()).collect())
            .unwrap_or_default()
    }

    pub(super) fn section_names(&self, object: &ObjectRef) -> Vec<String> {
        let Some(project) = self.project.as_ref() else {
            return Vec::new();
        };
        let sections = match object {
            ObjectRef::Catalog(n) => project.model.catalog(n).map(|c| &c.tabular_sections),
            ObjectRef::Document(n) => project.model.document(n).map(|d| &d.tabular_sections),
        };
        sections
            .map(|s| s.iter().map(|x| x.name.clone()).collect())
            .unwrap_or_default()
    }


    /// Rebuild the session configuration from the project model, keeping the
    /// object kinds the editable model does not represent (reports,
    /// enumerations, constants, data processors) so the tree does not lose
    /// them after an edit.
    pub(super) fn refresh_project_view(&mut self) {
        self.project_revision = self.project_revision.wrapping_add(1);
        let Some(project) = self.project.as_ref() else {
            return;
        };
        // Model now preserves all object kinds verbatim, so rebuild the
        // running configuration directly instead of appending old objects.
        let mut cfg = project.model.to_configuration();
        cfg.version = self.session.db.config.version.clone();
        cfg.subsystems = self.session.db.config.subsystems.clone();
        self.session.db.config = cfg;
    }

}


/// Rows for a populated «Общие» category: metadata descriptors of one CONFIG
/// class (e.g. 12 — общие модули, 6 — роли, 16 — функциональные опции).
/// Names are deduplicated (the same descriptor may occur under several GUIDs)
/// and filtered by the tree search query.
fn push_metadata_ref_rows(
    rows: &mut Vec<DRow>,
    cfg: &Configuration,
    kind_code: i64,
    key_prefix: &str,
    icon: TreeIcon,
    level: u8,
    query: &str,
) {
    let mut seen: HashSet<String> = HashSet::new();
    for r in cfg.metadata_refs.iter().filter(|r| r.kind_code == kind_code) {
        if !seen.insert(r.name.clone()) {
            continue;
        }
        if !query.is_empty()
            && !r.name.to_lowercase().contains(query)
            && !r.synonym.to_lowercase().contains(query)
        {
            continue;
        }
        rows.push(DRow {
            key: format!("{}:{}", key_prefix, r.guid),
            label: r.name.clone(),
            level,
            icon,
            expandable: false,
            expanded: false,
        });
    }
}
