use super::*;

impl App {
    pub(super) fn ensure_project(&mut self) {
        if self.project.is_none() {
            self.project_revision = self.project_revision.wrapping_add(1);
            self.project = Some(Project::new(ConfigModel::from_configuration(
                &self.session.db.config,
            )));
        }
        if !self.recent_loaded {
            self.recent = default_recent_path()
                .map(RecentProjects::load)
                .unwrap_or_default();
            self.recent_loaded = true;
        }
    }

    pub(super) fn notify(&mut self, message: impl Into<String>, now: f64) {
        self.project_notice = Some((message.into(), now));
    }


    /// Show an operation error as a toast in enterprise mode (the same slot as
    /// the «Данные записаны»-style notices), so failures are never silent.
    pub(super) fn show_error(&mut self, message: impl Into<String>, now: f64) {
        self.toast_lines = Some(("Ошибка".to_string(), message.into(), now));
    }

    pub(super) fn save_recent_list(&self) {
        if let Some(path) = default_recent_path() {
            // A recent list that cannot be written is not fatal.
            let _ = self.recent.save(path);
        }
    }


    /// Make `project` the current one and mirror it into the designer tree.
    pub(super) fn adopt_project(&mut self, project: Project) {
        self.session.db.config = project.model.to_configuration();
        self.project_revision = self.project_revision.wrapping_add(1);
        self.reset_designer_view();
        self.project = Some(project);
    }


    /// Loads `*.fext` files stored next to the current project file into
    /// `session.db.form_extensions`; returns how many new extensions were added.
    pub(super) fn sync_project_form_extensions(&mut self) -> Result<usize, String> {
        let Some(project) = self.project.as_ref() else {
            return Ok(0);
        };
        let extensions = project
            .load_form_extensions()
            .map_err(|e| e.to_string())?;
        let mut added = 0;
        for extension in extensions {
            if self.session.db.add_form_extension(extension) {
                added += 1;
            }
        }
        Ok(added)
    }


    /// Designer action: reload companion `.fext` form extensions and report.
    pub(super) fn reload_project_form_extensions(&mut self, now: f64) {
        if self.project.is_none() {
            self.notify("Нет открытого проекта", now);
            return;
        }
        match self.sync_project_form_extensions() {
            Ok(added) => self.notify(
                format!(
                    "Расширения форм загружены: новых {}, всего {}",
                    added,
                    self.session.db.form_extensions.len()
                ),
                now,
            ),
            Err(e) => self.notify(format!("Не удалось загрузить расширения форм: {}", e), now),
        }
    }


    /// Reset the transient designer tree/properties state (after the session
    /// configuration changed underneath it).
    pub(super) fn reset_designer_view(&mut self) {
        self.designer_sel = "root".into();
        self.designer_expanded = HashSet::from(["root".to_string()]);
        self.designer_props = None;
        self.designer_scroll = 0.0;
        self.props_scroll = 0.0;
        self.designer_focus = None;
        self.designer_edit.clear();
        self.designer_type_menu = None;
        self.designer_kind_menu = None;
        self.designer_warning = None;
        self.designer_actions_menu = false;
        self.designer_delete = None;
    }

    pub(super) fn open_project_path(&mut self, path: &Path, now: f64) {
        match Project::open(path) {
            Ok(project) => {
                self.recent.add_prune(path.to_path_buf());
                self.save_recent_list();
                self.adopt_project(project);
                let extra = match self.sync_project_form_extensions() {
                    Ok(added) if added > 0 => format!("; расширений форм: {}", added),
                    Ok(_) => String::new(),
                    Err(e) => format!(" (расширения форм: {})", e),
                };
                self.notify(format!("Проект открыт: {}{}", path.display(), extra), now);
            }
            Err(e) => {
                if !path.exists() {
                    self.recent.remove(path);
                    self.save_recent_list();
                }
                self.notify(format!("Не удалось открыть: {}", e), now);
            }
        }
    }

    pub(super) fn save_current(&mut self, now: f64) {
        let result = match self.project.as_mut() {
            Some(project) => project.save(),
            None => return,
        };
        match result {
            Ok(()) => {
                if let Some(path) = self.project.as_ref().and_then(|p| p.path.clone()) {
                    self.recent.add_prune(path);
                    self.save_recent_list();
                }
                self.notify("Проект сохранён", now);
            }
            Err(e) => self.notify(format!("Не удалось сохранить: {}", e), now),
        }
    }

    pub(super) fn open_path_dialog(&mut self, action: DialogAction) {
        let current = self.project.as_ref().and_then(|p| p.path.clone());
        let text = match action {
            DialogAction::SaveAs => current
                .or_else(|| {
                    std::env::current_dir()
                        .ok()
                        .map(|d| d.join("configuration.txt"))
                })
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            DialogAction::Open => self
                .recent
                .items()
                .first()
                .cloned()
                .or(current)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            DialogAction::SaveConfigToBase => self
                .session
                .source_base()
                .map(|p| {
                    let stem = p
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("base");
                    p.with_file_name(format!("{}-copy.1CD", stem))
                })
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        };
        self.path_dialog = Some(PathDialog {
            action,
            text,
            error: None,
        });
        self.designer_focus = None;
        self.designer_type_menu = None;
        self.designer_kind_menu = None;
        self.file_menu_open = false;
    }

    pub(super) fn commit_path_dialog(&mut self, now: f64) {
        let Some(dialog) = self.path_dialog.take() else {
            return;
        };
        let text = dialog.text.trim().to_string();
        if text.is_empty() {
            self.path_dialog = Some(PathDialog {
                action: dialog.action,
                text: dialog.text,
                error: Some("Укажите путь к файлу".into()),
            });
            return;
        }
        let path = PathBuf::from(&text);
        match dialog.action {
            DialogAction::Open => match Project::open(&path) {
                Ok(project) => {
                    self.recent.add_prune(path);
                    self.save_recent_list();
                    self.adopt_project(project);
                    let extra = match self.sync_project_form_extensions() {
                        Ok(added) if added > 0 => format!("; расширений форм: {}", added),
                        Ok(_) => String::new(),
                        Err(e) => format!(" (расширения форм: {})", e),
                    };
                    self.notify(format!("Проект открыт: {}{}", text, extra), now);
                }
                Err(e) => {
                    self.path_dialog = Some(PathDialog {
                        action: dialog.action,
                        text: dialog.text,
                        error: Some(e.to_string()),
                    });
                }
            },
            DialogAction::SaveAs => {
                let result = match self.project.as_mut() {
                    Some(project) => project.save_as(&path),
                    None => return,
                };
                match result {
                    Ok(()) => {
                        self.recent.add_prune(path);
                        self.save_recent_list();
                        self.notify(format!("Проект сохранён: {}", text), now);
                    }
                    Err(e) => {
                        self.path_dialog = Some(PathDialog {
                            action: dialog.action,
                            text: dialog.text,
                            error: Some(e.to_string()),
                        });
                    }
                }
            }
            DialogAction::SaveConfigToBase => {
                let Some(model) = self.project.as_ref().map(|p| p.model.clone()) else {
                    self.notify("Нет открытого проекта", now);
                    return;
                };
                let Some(source) = self.session.source_base().map(Path::to_path_buf) else {
                    self.notify(
                        "Нет исходной базы: откройте сеанс из реальной базы (REMOVE1C_BASE)",
                        now,
                    );
                    return;
                };
                // First the data, then the configuration of the same copy.
                if let Err(e) = self.session.save_to(&path) {
                    self.path_dialog = Some(PathDialog {
                        action: dialog.action,
                        text: dialog.text,
                        error: Some(e),
                    });
                    return;
                }
                match rewrite_configuration_in_file(&path, &model, &source) {
                    Ok(report) => {
                        let detail = if report.changed_files.is_empty() {
                            "изменений нет".to_string()
                        } else {
                            format!(
                                "изменено файлов конфигурации: {}",
                                report.changed_files.len()
                            )
                        };
                        self.toast_lines =
                            Some(("Конфигурация сохранена в базу".to_string(), detail, now));
                    }
                    Err(e) => {
                        self.toast_lines = Some((
                            "Не удалось сохранить конфигурацию".to_string(),
                            e.to_string(),
                            now,
                        ));
                    }
                }
            }
        }
    }

    pub(super) fn do_file_action(&mut self, action: FileAction, now: f64) {
        match action {
            FileAction::New => {
                let mut project =
                    Project::new(ConfigModel::new("Новая конфигурация", "Новая конфигурация"));
                // A project that was never saved has changes to save.
                project.mark_dirty();
                self.adopt_project(project);
                self.notify("Создан новый проект (не сохранён)", now);
            }
            FileAction::Open => self.open_path_dialog(DialogAction::Open),
            FileAction::Save => {
                if self.project.as_ref().and_then(|p| p.path.as_ref()).is_some() {
                    self.save_current(now);
                } else {
                    self.open_path_dialog(DialogAction::SaveAs);
                }
            }
            FileAction::SaveAs => self.open_path_dialog(DialogAction::SaveAs),
            FileAction::OpenRecent(path) => self.open_project_path(&path, now),
            FileAction::ApplyConfig => {
                if let Some(project) = self.project.as_ref() {
                    // A project smaller than the running base defaults to a
                    // merge so the base objects it does not describe survive.
                    self.apply_mode = default_apply_mode(
                        model_object_count(&project.model),
                        self.session.db.config.objects.len(),
                    );
                    self.refresh_apply_preview();
                    self.apply_confirm = true;
                } else {
                    self.notify("Нет открытого проекта", now);
                }
            }
            FileAction::SaveConfigToBase => {
                if self.project.is_none() {
                    self.notify("Нет открытого проекта", now);
                } else if self.session.source_base().is_none() {
                    self.notify(
                        "Нет исходной базы: откройте сеанс из реальной базы (REMOVE1C_BASE)",
                        now,
                    );
                } else {
                    self.open_path_dialog(DialogAction::SaveConfigToBase);
                }
            }
            // Modeled after the designer's «Предприятие» command: run the
            // enterprise client in this process on the project configuration.
            FileAction::LaunchEnterprise => self.launch_enterprise(now),
        }
    }


    /// Recompute the dialog preview for the current project and mode.
    ///
    /// Called when the dialog opens and after every mode change; it also
    /// disarms a pending destructive confirmation, so a change of mode always
    /// asks again. A failed preview (e.g. an invalid model) is kept as text:
    /// the dialog shows it in red and disables Да.
    pub(super) fn refresh_apply_preview(&mut self) {
        self.apply_destructive_confirm = false;
        let preview = match self.project.as_ref() {
            None => ApplyPreview::default(),
            Some(project) => {
                match self
                    .session
                    .preview_configuration_apply(&project.model, self.apply_mode)
                {
                    Ok(diff) => {
                        let mut summary = diff.summary();
                        if let Some(notice) = form_layout_apply_notice(&project.model) {
                            if !summary.is_empty() {
                                summary.push('\n');
                            }
                            summary.push_str(&notice);
                        }
                        ApplyPreview {
                            summary,
                            destructive: diff.has_destructive_changes(&self.session.db),
                            error: None,
                        }
                    }
                    Err(e) => ApplyPreview {
                        summary: String::new(),
                        destructive: false,
                        error: Some(e),
                    },
                }
            }
        };
        self.apply_preview = preview;
    }


    /// Apply the project model to the running database and rebuild the view.
    ///
    /// The mode chosen in the confirmation picks a full synchronization
    /// ([`Session::apply_configuration`]) or a merge that keeps base objects the
    /// project does not mention ([`Session::apply_configuration_merged`]).
    /// On success the designer tree and properties are rebuilt from the
    /// applied model. The project is saved (clearing its dirty flag) only when
    /// it already has a path, see [`save_project_after_apply`]; a never-saved
    /// project keeps its changes marked.
    pub(super) fn apply_project_configuration(&mut self, now: f64) {
        let Some(project) = self.project.take() else {
            self.notify("Нет открытого проекта", now);
            return;
        };
        let mode = self.apply_mode;
        // Full sync returns an ApplyError, merge a String: unify for the notice.
        let outcome: Result<ApplyReport, String> = match mode {
            ApplyMode::Merge => self.session.apply_configuration_merged(&project.model),
            ApplyMode::Full => self
                .session
                .apply_configuration(&project.model)
                .map_err(|e| e.to_string()),
        };
        match outcome {
            Ok(report) => {
                let mut project = project;
                let summary = match form_layout_apply_notice(&project.model) {
                    Some(notice) => format!("{}\n{}", apply_summary(&report), notice),
                    None => apply_summary(&report),
                };
                if save_project_after_apply(&project) {
                    if let Err(e) = project.save() {
                        self.notify(format!("Не удалось сохранить проект: {}", e), now);
                    } else if let Some(path) = project.path.clone() {
                        self.recent.add_prune(path);
                        self.save_recent_list();
                    }
                }
                if mode.is_merge() {
                    // The session now holds the merged configuration: keep it
                    // (the project is only the part it describes) and rebuild
                    // the tree from the session instead of adopting the model.
                    self.reset_designer_view();
                    self.project_revision = self.project_revision.wrapping_add(1);
                    self.project = Some(project);
                } else {
                    // The session now runs the applied configuration; rebuilding
                    // from the project model drops stale tree/properties state.
                    self.adopt_project(project);
                }
                self.toast_lines =
                    Some(("Конфигурация применена".to_string(), summary, now));
            }
            Err(e) => {
                self.project_revision = self.project_revision.wrapping_add(1);
                self.project = Some(project);
                self.notify(format!("Не удалось применить конфигурацию: {}", e), now);
            }
        }
    }


    /// Start the enterprise client on the project configuration, in process.
    /// Record the model state before a GUI edit so Undo can restore it.
    /// Pushes only when the edit actually changed the model.
    pub(super) fn record_undo_snapshot(&mut self, before: Option<ConfigModel>) {
        let Some(before) = before else {
            return;
        };
        let Some(project) = self.project.as_ref() else {
            return;
        };
        if project.model != before {
            self.undo_stack.push(before);
            if self.undo_stack.len() > 12 {
                self.undo_stack.remove(0);
            }
            self.redo_stack.clear();
        }
    }

    pub(super) fn undo_model(&mut self, now: f64) {
        let Some(prev) = self.undo_stack.pop() else {
            self.notify("Нечего отменять", now);
            return;
        };
        let current = match self.project.as_mut() {
            Some(project) => {
                let current = std::mem::replace(&mut project.model, prev);
                project.mark_dirty();
                current
            }
            None => return,
        };
        self.redo_stack.push(current);
        self.designer_focus = None;
        self.designer_edit.clear();
        self.designer_warning = None;
        self.designer_type_menu = None;
        self.designer_kind_menu = None;
        self.refresh_project_view();
        self.notify("Действие отменено", now);
    }

    pub(super) fn redo_model(&mut self, now: f64) {
        let Some(next) = self.redo_stack.pop() else {
            self.notify("Нечего повторять", now);
            return;
        };
        let current = match self.project.as_mut() {
            Some(project) => {
                let current = std::mem::replace(&mut project.model, next);
                project.mark_dirty();
                current
            }
            None => return,
        };
        self.undo_stack.push(current);
        self.designer_focus = None;
        self.designer_edit.clear();
        self.designer_warning = None;
        self.refresh_project_view();
        self.notify("Действие повторено", now);
    }

    pub(super) fn tree_search_matches(&self) -> Vec<String> {
        let q = self.designer_search.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        self.session
            .db
            .config
            .objects
            .iter()
            .filter(|o| {
                o.name.to_lowercase().contains(&q) || o.synonym.to_lowercase().contains(&q)
            })
            .map(|o| format!("obj:{}", o.name))
            .collect()
    }

    pub(super) fn find_next_in_tree(&mut self, forward: bool, now: f64) {
        let matches = self.tree_search_matches();
        if matches.is_empty() {
            self.notify(
                if self.designer_search.trim().is_empty() {
                    "Введите строку поиска в поле поиска (Ctrl+F)".to_string()
                } else {
                    format!("По запросу «{}» ничего не найдено", self.designer_search.trim())
                },
                now,
            );
            return;
        }
        let pos = matches.iter().position(|k| k == &self.designer_sel);
        let idx = match (pos, forward) {
            (Some(i), true) => (i + 1) % matches.len(),
            (Some(i), false) => (i + matches.len() - 1) % matches.len(),
            (None, true) => 0,
            (None, false) => matches.len() - 1,
        };
        let key = matches[idx].clone();
        let name = key.trim_start_matches("obj:").to_string();
        self.designer_expanded.insert("root".into());
        if let Some(obj) = self.session.db.config.object(&name) {
            self.designer_expanded
                .insert(format!("folder:{}", object_kind_branch(&obj.kind)));
        }
        self.designer_sel = key;
        self.designer_props = None;
    }

    pub(super) fn export_target(&self, name: &str) -> PathBuf {
        let dir = self
            .source_path
            .as_deref()
            .map(|raw| {
                let raw_path = Path::new(raw);
                let resolved = remove_1c::startup::resolve_base_source(raw_path)
                    .unwrap_or_else(|_| raw_path.to_path_buf());
                remove_1c::startup::work_dir_for(&resolved)
            })
            .unwrap_or_else(|| std::env::temp_dir().join("remove-1c-export"));
        dir.join(name)
    }

    pub(super) fn write_export(&mut self, name: &str, content: &str, now: f64) -> Option<PathBuf> {
        let path = self.export_target(name);
        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                self.notify(format!("Не удалось создать каталог {}: {}", parent.display(), e), now);
                return None;
            }
        }
        match std::fs::write(&path, content) {
            Ok(()) => Some(path),
            Err(e) => {
                self.notify(format!("Не удалось записать {}: {}", path.display(), e), now);
                None
            }
        }
    }


    /// Printable text listing of the configuration tree (used by the toolbar
    /// «Печать», «Предпросмотр» and «Список документов» actions). The leading
    /// header lines and per-object lines are kept stable; module sizes, form
    /// layout element counts and a summary by object kind are appended.
    pub(super) fn config_tree_text(&self) -> String {
        let cfg = &self.session.db.config;
        let mut out = String::new();
        out.push_str(&format!("Конфигурация: {} ({})\n", cfg.name, cfg.synonym));
        out.push_str(&format!("Версия: {}\n", cfg.version));
        out.push_str(&format!("Объектов: {}\n\n", cfg.objects.len()));
        let mut attrs = 0usize;
        let mut tabs = 0usize;
        let mut forms = 0usize;
        let mut modules = 0usize;
        let mut elements = 0usize;
        for obj in &cfg.objects {
            out.push_str(&format!("{} {}\n", object_kind_label(&obj.kind), obj.name));
            if !obj.synonym.is_empty() && obj.synonym != obj.name {
                out.push_str(&format!("    Синоним: {}\n", obj.synonym));
            }
            if !obj.module.is_empty() {
                modules += 1;
                out.push_str(&format!(
                    "    Модуль: {} симв.\n",
                    obj.module.chars().count()
                ));
            }
            attrs += obj.attributes.len();
            for a in &obj.attributes {
                out.push_str(&format!("    Реквизит {} : {}\n", a.name, type_name(&a.ty)));
            }
            tabs += obj.tabular_sections.len();
            for ts in &obj.tabular_sections {
                out.push_str(&format!("    Табличная часть {}\n", ts.name));
                attrs += ts.attributes.len();
                for a in &ts.attributes {
                    out.push_str(&format!("        Реквизит {} : {}\n", a.name, type_name(&a.ty)));
                }
            }
            forms += obj.forms.len();
            for f in &obj.forms {
                out.push_str(&format!("    Форма {} ({})\n", f.name, form_kind_label(f.kind)));
                if let Some(layout) = &f.layout {
                    elements += layout.elements.len();
                }
            }
        }
        out.push_str("\nСостав по видам:\n");
        for kind in [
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
        ] {
            let n = cfg.objects.iter().filter(|o| o.kind == kind).count();
            if n > 0 {
                out.push_str(&format!("  {}: {}\n", object_kind_label(&kind), n));
            }
        }
        out.push_str("\nИтого:\n");
        out.push_str(&format!("  Объектов: {}\n", cfg.objects.len()));
        out.push_str(&format!("  Реквизитов: {}\n", attrs));
        out.push_str(&format!("  Табличных частей: {}\n", tabs));
        out.push_str(&format!("  Форм: {}\n", forms));
        if elements > 0 {
            out.push_str(&format!("  Элементов форм: {}\n", elements));
        }
        if modules > 0 {
            out.push_str(&format!("  Модулей: {}\n", modules));
        }
        let subsystems = cfg.subsystem_defs.len().max(cfg.subsystems.len());
        out.push_str(&format!("  Подсистем: {}\n", subsystems));
        if !cfg.subsystems.is_empty() {
            out.push_str(&format!("  Разделы: {}\n", cfg.subsystems.join(", ")));
        }
        out
    }

}

/// Explicit warning shown in the apply confirmation and result toast when the
/// model carries form data the CONFIG layout writer cannot store faithfully
/// (unsupported element kinds or data paths on kinds that have no data-path
/// field). Form attributes, commands and basic field/group/button/table
/// elements are written to CONFIG and produce no warning.
fn form_layout_apply_notice(model: &ConfigModel) -> Option<String> {
    use remove_1c::meta::config_edit::{
        form_element_data_path_written_to_config, form_element_kind_written_to_config,
    };
    let mut names: Vec<String> = Vec::new();
    let mut details: Vec<String> = Vec::new();
    let mut check_form = |object: &str, form: &remove_1c::designer::model::FormDef| {
        let mut problems = Vec::new();
        for element in &form.elements {
            if !form_element_kind_written_to_config(&element.kind) {
                problems.push(format!(
                    "элемент {}: вид «{}» не записывается",
                    element.name, element.kind
                ));
            } else if element.data_path.is_some()
                && !form_element_data_path_written_to_config(&element.kind)
            {
                problems.push(format!(
                    "элемент {}: путь данных для вида «{}» не записывается",
                    element.name, element.kind
                ));
            }
        }
        if !problems.is_empty() {
            names.push(format!("{}.{}", object, form.name));
            for problem in problems {
                details.push(format!("{}.{}: {}", object, form.name, problem));
            }
        }
    };
    for catalog in &model.catalogs {
        for form in &catalog.forms {
            check_form(&catalog.name, form);
        }
    }
    for document in &model.documents {
        for form in &document.forms {
            check_form(&document.name, form);
        }
    }
    if names.is_empty() {
        return None;
    }
    let shown = if names.len() > 3 {
        format!("{} и ещё {}", names[..3].join(", "), names.len() - 3)
    } else {
        names.join(", ")
    };
    let detail_text = if details.len() > 3 {
        format!("{} и ещё {}", details[..3].join("; "), details.len() - 3)
    } else {
        details.join("; ")
    };
    Some(format!(
        "Внимание: часть элементов форм ({}) не записываются в CONFIG: {}",
        shown, detail_text
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use remove_1c::designer::model::{FormDef, FormElementDef, FormKind};

    #[test]
    fn apply_notice_is_absent_for_supported_form_layout_data() {
        use remove_1c::designer::model::{FormAttrDef, FormCommandDef};
        let mut model = ConfigModel::new("Тест", "Тест");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        let object = remove_1c::designer::model::ObjectRef::catalog("Номенклатура");
        let mut form = FormDef::new("ФормаЭлемента", "Форма элемента", FormKind::Item);
        form.attributes.push(FormAttrDef::new("Заголовок", "Заголовок"));
        form.commands.push(FormCommandDef::new("Записать", "Записать"));
        form.elements.push(FormElementDef {
            name: "ПолеНаименование".into(),
            kind: "field".into(),
            data_path: Some("Наименование".into()),
            title: Some("Наименование".into()),
        });
        model.add_form(&object, form).unwrap();
        assert!(form_layout_apply_notice(&model).is_none());
    }

    #[test]
    fn apply_notice_lists_forms_with_unsupported_layout_data() {
        let mut model = ConfigModel::new("Тест", "Тест");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        let object = remove_1c::designer::model::ObjectRef::catalog("Номенклатура");
        let mut form = FormDef::new("ФормаЭлемента", "Форма элемента", FormKind::Item);
        form.elements
            .push(FormElementDef::new("Необычный", "custom_widget"));
        model.add_form(&object, form).unwrap();
        let notice = form_layout_apply_notice(&model).expect("notice");
        assert!(notice.contains("Номенклатура.ФормаЭлемента"));
        assert!(notice.contains("CONFIG"));
        assert!(notice.contains("не записываются"));
    }
}
