use super::*;

impl App {
    pub(super) fn blank() -> App {
        let (today_y, today_m, _) = today_ymd();
        App {
            session: Session::new(),
            doc_sel: 1,
            line_sel: 0,
            last_click: 0.0,
            last_row: -1,
            focus_col: 1,
            editing: false,
            edit_buf: String::new(),
            picker_open: false,
            picker_sel: 0,
            nom_highlight: false,
            maximized: false,
            field_focus: 0,
            field_buf: String::new(),
            cat_sel: 0,
            pickall_open: false,
            pickall_sel: 0,
            del_confirm: false,
            doc_dirty: false,
            close_confirm: false,
            toast_lines: None,
            mode_designer: false,
            designer_sel: "root".into(),
            designer_expanded: HashSet::from(["root".to_string()]),
            designer_scroll: 0.0,
            tree_cache: std::rc::Rc::new(Vec::new()),
            tree_cache_sig: 0,
            tree_cache_query: String::new(),
            designer_props: None,
            props_scroll: 0.0,
            designer_last_key: String::new(),
            designer_focus: None,
            designer_edit: String::new(),
            designer_type_menu: None,
            designer_kind_menu: None,
            designer_warning: None,
            designer_actions_menu: false,
            designer_delete: None,
            project: None,
            recent: RecentProjects::new(),
            recent_loaded: false,
            file_menu_open: false,
            path_dialog: None,
            apply_confirm: false,
            apply_mode: ApplyMode::Full,
            apply_preview: ApplyPreview::default(),
            apply_destructive_confirm: false,
            project_notice: None,
            last_window_title: String::new(),
            editor_open: false,
            editor_object: String::new(),
            editor_page: 0,
            editor_focus: None,
            editor_edit: String::new(),
            editor_orig: String::new(),
            editor_caret: 0,
            editor_sel_anchor: None,
            editor_scroll_x: 0.0,
            editor_pos: None,
            editor_size: None,
            editor_maximized: false,
            editor_drag: None,
            editor_resize: None,
            editor_scroll: 0.0,
            editor_sel: None,
            editor_actions_menu: false,
            editor_sub_expanded: HashSet::new(),
            module_window_open: false,
            module_object: String::new(),
            module_title: String::new(),
            module_buf: String::new(),
            module_orig: String::new(),
            module_error: None,
            menu: None,
            menu_scroll: 0.0,
            menu_hover: None,
            calendar_open: false,
            cal_year: today_y,
            cal_month: today_m,
            cal_year_list: false,
            cal_month_focus: false,
            doc_search: String::new(),
            doc_search_focus: false,
            doc_filter_menu: false,
            tab_search: String::new(),
            tab_search_focus: false,
            save_notice: None,
            enterprise_commands: Vec::new(),
            enterprise_shell: None,
            enterprise_shell_drawing: false,
            register_list: None,
            generic_field: None,
            group_table_scroll: BTreeMap::new(),
            query_window_open: false,
            query_ctor: QueryConstructor::new(),
            query_from_input: String::new(),
            query_field_input: String::new(),
            query_condition_input: String::new(),
            query_order_input: String::new(),
            query_join_kind: JoinKind::Left,
            query_join_table_input: String::new(),
            query_join_on_input: String::new(),
            query_group_input: String::new(),
            query_having_input: String::new(),
            query_output: String::new(),
            query_error: String::new(),
            debug_window_open: false,
            debug_source: "Перем А;\nА = 1;\nА = А + 1;\nСообщить(А);".to_string(),
            debug_breakpoints: "3".to_string(),
            debug_session: None,
            debug_paused: false,
            debug_status: "Не запущен".to_string(),
            debug_locals: String::new(),
            debug_result: String::new(),
            messages_window_open: false,
            module_messages: Vec::new(),
            loading: None,
            load_error: None,
            source_path: None,
            data_snapshot_path: None,
            enterprise_state_path: None,
            list_scroll: 0.0,
            catalog_filter_marked: false,
            designer_menu: None,
            config_open: false,
            config_panel_w: designer_skin::PANEL_W,
            panel_resize_anchor: None,
            support_state: 0,
            support_choice: [0, 0],
            support_dialog_open: false,
            support_recalc_until: 0.0,
            designer_search: String::new(),
            designer_search_focus: false,
            designer_clipboard: String::new(),
            designer_help: false,
            designer_about: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            enterprise_commands_rev: 0,
            enterprise_commands_sig: 0,
            command_band_cache: view_cache::CommandBandCache::default(),
            list_layout_cache: view_cache::ListLayoutCache::default(),
            marked_filter_cache: view_cache::MarkedFilterCache::default(),
            item_view_cache: None,
            ent_home_cache: view_cache::KeyedCache::default(),
            ent_page_cache: view_cache::KeyedCache::default(),
            ent_search_cache: view_cache::KeyedCache::default(),
            ent_sections_epoch: 0,
            editor_tab_cache: view_cache::KeyedCache::default(),
            project_revision: 0,
        }
    }


    /// Begin loading a real base on a background thread. The window opens
    /// immediately and shows a loading screen; the UI stays responsive. All
    /// heavy startup work (opening the base, applying a startup project,
    /// overlaying the data snapshot, loading form extensions, building the
    /// command list / save-copy notice) runs on the loader thread.
    pub(super) fn start_loading(&mut self, raw_path: String, designer_mode: bool) {
        let trimmed = raw_path.trim().to_string();
        self.source_path = Some(trimmed.clone());
        self.mode_designer = designer_mode;
        self.load_error = None;
        self.project = None;
        let (tx, rx) = std::sync::mpsc::channel();
        let path_for_thread = trimmed.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<LoadedBase, String> {
                let raw = PathBuf::from(&path_for_thread);
                let resolved = remove_1c::startup::resolve_base_source(&raw).unwrap_or(raw);
                let is_dt = remove_1c::startup::is_dt_file(&resolved);
                let is_cf = remove_1c::startup::is_cf_file(&resolved);
                let mut session = if is_dt {
                    if designer_mode {
                        Session::open_dt_config(&resolved)
                    } else {
                        Session::open_dt(&resolved)
                    }
                } else if is_cf {
                    Session::open_cf(&resolved)
                } else if designer_mode {
                    // Configurator needs only metadata: do not scan data tables.
                    Session::open_base_config(&resolved)
                } else {
                    Session::open_base(&resolved)
                }?;
                // Building the editable project snapshots every object to V8
                // text; do it on the loader thread while the spinner runs.
                let design_model = if designer_mode {
                    Some(ConfigModel::from_configuration(&session.db.config))
                } else {
                    None
                };
                let prepared = prepare_session(&mut session, Some(&path_for_thread), designer_mode);
                Ok(LoadedBase {
                    session,
                    design_model,
                    prepared,
                })
            })();
            let _ = tx.send(result);
        });
        self.loading = Some(AppLoad {
            rx,
            started: std::time::Instant::now(),
            label: if designer_mode {
                "Открытие конфигурации информационной базы...".to_string()
            } else {
                "Открытие информационной базы...".to_string()
            },
            path: trimmed,
        });
    }


    /// Loading screen (spinner + elapsed time) or a load error with a close
    /// button. Polls the background loader and switches to the main UI as soon
    /// as the session arrives.
    pub(super) fn draw_loading(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let rect = ui.max_rect();
        let p = ui.painter().clone();
        if let Some(load) = &self.loading {
            match load.rx.try_recv() {
                Ok(Ok(loaded)) => {
                    self.initialize_loaded(loaded);
                    ctx.request_repaint();
                    return;
                }
                Ok(Err(e)) => {
                    self.load_error = Some(format!(
                        "Не удалось открыть информационную базу:\n{}\n\n{}",
                        load.path, e
                    ));
                    self.loading = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(40));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.load_error = Some(format!(
                        "Не удалось открыть информационную базу:\n{}\n\nЗагрузчик неожиданно завершился.",
                        load.path
                    ));
                    self.loading = None;
                }
            }
        }
        p.rect_filled(rect, 0.0, egui::Color32::from_rgb(0xFB, 0xED, 0x9E));
        let cx = rect.center().x;
        let cy = rect.center().y;
        if let Some(err) = self.load_error.clone() {
            p.text(
                egui::pos2(cx, cy - 70.0),
                egui::Align2::CENTER_CENTER,
                "Ошибка открытия информационной базы",
                egui::FontId::proportional(20.0),
                egui::Color32::from_rgb(0x8B, 0x1A, 0x1A),
            );
            for (i, line) in err.lines().enumerate() {
                p.text(
                    egui::pos2(cx, cy - 34.0 + i as f32 * 20.0),
                    egui::Align2::CENTER_CENTER,
                    line,
                    egui::FontId::proportional(14.0),
                    egui::Color32::from_rgb(0x30, 0x30, 0x30),
                );
            }
            let btn = egui::Rect::from_center_size(egui::pos2(cx, cy + 96.0), egui::vec2(130.0, 30.0));
            let hovered = ctx
                .input(|i| i.pointer.latest_pos())
                .map(|pt| btn.contains(pt))
                .unwrap_or(false);
            p.rect_filled(
                btn,
                0.0,
                if hovered {
                    egui::Color32::from_rgb(0xF6, 0xE6, 0x8F)
                } else {
                    egui::Color32::from_rgb(0xFA, 0xF0, 0xB4)
                },
            );
            p.rect_stroke(
                btn,
                0.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0x8A, 0x7E, 0x3A)),
                egui::StrokeKind::Inside,
            );
            p.text(
                btn.center(),
                egui::Align2::CENTER_CENTER,
                "Закрыть",
                egui::FontId::proportional(14.0),
                egui::Color32::BLACK,
            );
            if hovered && ctx.input(|i| i.pointer.primary_clicked()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            let _ = p.rect_filled(rect, 0.0, egui::Color32::TRANSPARENT);
            // repaint only on pointer movement over the button
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
            return;
        }
        let Some(load) = &self.loading else {
            return;
        };
        let elapsed = load.started.elapsed().as_secs_f32();
        p.text(
            egui::pos2(cx, cy - 46.0),
            egui::Align2::CENTER_CENTER,
            "remove-1c",
            egui::FontId::proportional(26.0),
            egui::Color32::from_rgb(0x8A, 0x1C, 0x1C),
        );
        p.text(
            egui::pos2(cx, cy - 6.0),
            egui::Align2::CENTER_CENTER,
            &load.label,
            egui::FontId::proportional(16.0),
            egui::Color32::from_rgb(0x22, 0x22, 0x22),
        );
        p.text(
            egui::pos2(cx, cy + 16.0),
            egui::Align2::CENTER_CENTER,
            &load.path,
            egui::FontId::proportional(13.0),
            egui::Color32::from_rgb(0x50, 0x50, 0x50),
        );
        // rotating spinner: 8 dots around a circle
        let center = egui::pos2(cx, cy + 58.0);
        let phase = (elapsed * 2.2) as i64;
        for i in 0..8 {
            let a = (i as f32 + phase as f32 * 0.9) * std::f32::consts::TAU / 8.0;
            let dot = egui::pos2(center.x + a.cos() * 14.0, center.y + a.sin() * 14.0);
            let alpha = 40 + ((i as i64 - phase).rem_euclid(8) * 25) as u8;
            p.circle_filled(dot, 3.0, egui::Color32::from_rgba_unmultiplied(0x55, 0x3A, 0x00, alpha.min(235)));
        }
        p.text(
            egui::pos2(cx, cy + 88.0),
            egui::Align2::CENTER_CENTER,
            format!("Загрузка... {:.1} с", elapsed),
            egui::FontId::proportional(13.0),
            egui::Color32::from_rgb(0x50, 0x50, 0x50),
        );
        ctx.request_repaint_after(std::time::Duration::from_millis(40));
    }


    /// Initialize the application once a session is available: apply the
    /// startup project / work-dir project, overlay the saved data snapshot,
    /// load form extensions and reset startup navigation.
    ///
    /// This direct entry point is used by `App::default` (demo session) and
    /// tests; real base loading runs [`prepare_session`] on the loader thread
    /// and calls [`Self::initialize_loaded`] so none of the heavy work blocks
    /// the UI thread.
    pub(super) fn initialize(
        &mut self,
        mut session: Session,
        designer_mode: bool,
        design_model: Option<ConfigModel>,
    ) {
        let prepared = prepare_session(&mut session, self.source_path.as_deref(), designer_mode);
        self.finish_initialize(session, designer_mode, design_model, prepared);
    }

    /// Install a session prepared on the background loader thread.
    pub(super) fn initialize_loaded(&mut self, loaded: LoadedBase) {
        let designer_mode = self.mode_designer;
        self.finish_initialize(
            loaded.session,
            designer_mode,
            loaded.design_model,
            loaded.prepared,
        );
    }

    fn finish_initialize(
        &mut self,
        session: Session,
        designer_mode: bool,
        design_model: Option<ConfigModel>,
        prepared: PreparedSession,
    ) {
        self.mode_designer = designer_mode;
        self.loading = None;
        self.load_error = None;
        // Work dir for this base: enterprise shell favorites/history live next
        // to the data snapshot prepared by the loader.
        self.enterprise_state_path = prepared.enterprise_state_path;
        if !designer_mode {
            if prepared.snapshot_path.is_some() {
                self.data_snapshot_path = prepared.snapshot_path;
            }
        }
        self.enterprise_commands = prepared.enterprise_commands;
        self.enterprise_commands_sig = prepared.enterprise_commands_sig;
        self.enterprise_commands_rev = self.enterprise_commands_rev.wrapping_add(1);
        self.session = session;
        self.save_notice = prepared.save_notice;
        // Optional startup project: REMOVE1C_PROJECT=<path> opens a saved
        // configurator project (designer mode only); otherwise the work-dir
        // project of this base is reopened so edits survive restarts.
        if self.mode_designer {
            if self.project.is_none() {
                if let Some(model) = design_model {
                    self.project = Some(Project::new(model));
                }
            }
            if let Some(p) = prepared.env_project.or_else(|| {
                prepared
                    .work_project
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
            }) {
                self.open_project_path(Path::new(p.trim()), 0.0);
            }
        } else {
            // Real configurations with subsystem metadata start in the
            // data-driven enterprise shell (login -> start page / sections).
            self.reset_enterprise_shell();
            // Startup navigation for screenshots/automation: REMOVE1C_GUI_OPEN
            // names an object of the running configuration (the same command as
            // a band link) and REMOVE1C_GUI_ITEM opens its item form.
            self.apply_startup_navigation();
        }
    }


    /// Save the enterprise data snapshot (catalogs, documents, registers...)
    /// when a snapshot path is associated with the opened base.
    pub(super) fn persist_data_snapshot(&self) {
        let Some(path) = &self.data_snapshot_path else {
            return;
        };
        if self.mode_designer {
            return;
        }
        if let Err(e) = self.session.save_data_snapshot(path) {
            eprintln!("warning: failed to save data snapshot {}: {}", path.display(), e);
        }
    }
}

/// Heavy startup preparation that does not need the UI. It used to run on
/// the UI thread inside `initialize` right after the loading spinner
/// disappeared (project apply, data snapshot overlay, form extensions,
/// startup save-copy notice and building the command list); it now runs on
/// the background loader thread. The direct `initialize` path still calls it
/// synchronously so tests/demo startup keep the same behaviour.
pub(super) fn prepare_session(
    session: &mut Session,
    source_path: Option<&str>,
    designer_mode: bool,
) -> PreparedSession {
    let base_loaded = source_path.is_some();
    // Work dir for this base (project + enterprise data snapshot), if any.
    let work_dir = source_path.and_then(|raw| {
        let raw_path = Path::new(raw);
        let resolved = remove_1c::startup::resolve_base_source(raw_path)
            .unwrap_or_else(|_| raw_path.to_path_buf());
        Some(remove_1c::startup::work_dir_for(&resolved))
    });
    // Enterprise shell favorites/history are kept per base and per user
    // in the same work directory as the data snapshot.
    let enterprise_state_path = work_dir
        .as_ref()
        .map(|d| enterprise_state::enterprise_state_file(d));
    let env_project = std::env::var("REMOVE1C_PROJECT")
        .ok()
        .filter(|p| !p.trim().is_empty());
    let work_project = work_dir
        .as_ref()
        .map(|d| d.join("project.txt"))
        .filter(|p| p.exists());
    // Enterprise mode: apply the saved project's configuration to the
    // loaded base (explicit REMOVE1C_PROJECT wins over the work-dir project).
    let mut applied_project = false;
    let mut snapshot_path = None;
    if !designer_mode {
        let project_to_apply = env_project
            .clone()
            .or_else(|| work_project.as_ref().map(|p| p.to_string_lossy().into_owned()));
        if let Some(p) = project_to_apply {
            match ConfigModel::load_from_file(Path::new(p.trim())) {
                Ok(model) => match remove_1c::apply_config::apply_to_db(&model, &mut session.db) {
                    Ok(_) => applied_project = true,
                    Err(e) => eprintln!(
                        "warning: failed to apply REMOVE1C_PROJECT={}: {}; keeping current base",
                        p, e
                    ),
                },
                Err(e) => eprintln!(
                    "warning: failed to load REMOVE1C_PROJECT={}: {}; keeping current base",
                    p, e
                ),
            }
        }
        // Overlay the enterprise data snapshot saved by earlier sessions.
        if let Some(dir) = &work_dir {
            let snap = dir.join("data.snapshot");
            match session.load_data_snapshot_file(&snap) {
                Ok(true) => eprintln!("loaded data snapshot {}", snap.display()),
                Ok(false) => {}
                Err(e) => eprintln!("warning: failed to load data snapshot: {}", e),
            }
            snapshot_path = Some(snap);
        }
    }
    if !base_loaded && !applied_project && std::env::var("REMOVE1C_SEED").is_ok() {
        session.seed_gui_demo();
    }
    // Optional managed form extensions: REMOVE1C_FORM_EXTENSIONS=<file.fext|dir>
    // loads V8 form-extension files applied when matching forms are built.
    if let Some(p) = std::env::var("REMOVE1C_FORM_EXTENSIONS")
        .ok()
        .filter(|p| !p.trim().is_empty())
    {
        match session.db.load_form_extensions(Path::new(p.trim())) {
            Ok(n) => eprintln!("loaded {} form extension(s) from {}", n, p.trim()),
            Err(e) => eprintln!(
                "warning: failed to load REMOVE1C_FORM_EXTENSIONS={}: {}",
                p.trim(),
                e
            ),
        }
    }
    // Optional write-back on startup: REMOVE1C_SAVE_TO=<copy path> saves the
    // loaded base into a copy (never the source) and shows a toast.
    let save_requested = std::env::var("REMOVE1C_SAVE_TO")
        .map(|p| !p.trim().is_empty())
        .unwrap_or(false);
    let save_notice = save_requested.then(|| save_copy_notice(session, &save_copy_target()));
    let enterprise_commands_sig = enterprise_commands_signature(&session.db.config);
    let enterprise_commands = enterprise_commands(&session.db.config);
    PreparedSession {
        enterprise_commands,
        enterprise_commands_sig,
        save_notice,
        snapshot_path,
        enterprise_state_path,
        env_project,
        work_project,
    }
}
