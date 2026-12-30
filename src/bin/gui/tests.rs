use super::*;
use enterprise::*;
use enterprise_shell::*;
use enterprise_state::*;
use remove_1c::core::migration::MigrationPlan;
use std::collections::BTreeMap;

#[test]
#[test]
fn command_band_cache_lays_out_only_visible_links_and_reuses_geometry() {
    let commands: Vec<EnterpriseCommand> = (0..1500)
        .map(|i| EnterpriseCommand {
            name: format!("Объект{}", i),
            title: format!("Объект конфигурации номер {}", i),
            kind: EnterpriseObjectKind::Catalog,
        })
        .collect();
    let mut cache = view_cache::CommandBandCache::default();
    let measured = std::cell::Cell::new(0usize);
    let mut measure = |title: &str| {
        measured.set(measured.get() + 1);
        title.chars().count() as f32 * 7.0
    };
    let first = cache
        .layout(1, &commands, 0.0, 0.0, 800.0, &mut measure)
        .to_vec();
    assert!(!first.is_empty());
    assert!(
        measured.get() <= 20,
        "only the links that fit the band may be measured, got {}",
        measured.get()
    );
    assert!(measured.get() < commands.len());
    let measured_after_first = measured.get();
    // Measured band geometry: start x=18, 24px gap, visible links inside the band.
    assert!((first[0].0.left() - 18.0).abs() < 0.01);
    let width0 = commands[first[0].1].title.chars().count() as f32 * 7.0;
    assert!((first[1].0.left() - (18.0 + width0 + 24.0)).abs() < 0.01);
    for (rect, _) in &first {
        assert!(rect.left() >= 18.0);
        assert!(rect.right() <= 800.0 - 12.0 + 0.01 || first.len() == 1);
        assert!(rect.height() == 22.0);
    }
    // Second frame with unchanged revision/width measures nothing.
    let cached = cache.layout(1, &commands, 0.0, 0.0, 800.0, &mut measure);
    assert_eq!(measured.get(), measured_after_first);
    assert_eq!(cached, first.as_slice());
    // A new revision or width recomputes.
    let _ = cache.layout(2, &commands, 0.0, 0.0, 800.0, &mut measure);
    assert_eq!(measured.get(), measured_after_first * 2);
    let _ = cache.layout(2, &commands, 0.0, 0.0, 600.0, &mut measure);
    assert!(measured.get() > measured_after_first * 2);
    // Hit testing only matches visible links.
    let visible = cache.visible().to_vec();
    let hit = view_cache::command_at_visible(&commands, &visible, visible[1].0.center());
    assert_eq!(hit.map(|c| c.name.as_str()), Some(commands[visible[1].1].name.as_str()));
    assert!(view_cache::command_at_visible(
        &commands,
        &visible,
        egui::pos2(799.0, 10.0)
    )
    .is_none());
}

#[test]
fn list_table_layout_cache_reuses_layout_until_key_changes() {
    let app = demo_app_with_list("Заказы");
    let mut list = ListForm::open(&app.session.db, "Заказы").unwrap();
    let mut cache = view_cache::ListLayoutCache::default();
    let mut builds = 0usize;
    let key = (list.instance_id(), list.layout_revision(), 784.0f32.to_bits());
    let first = cache.get_or_build(key, || {
        builds += 1;
        view_cache::build_list_table_layout(&list.model, 784.0)
    });
    let second = cache.get_or_build(key, || {
        builds += 1;
        view_cache::build_list_table_layout(&list.model, 784.0)
    });
    assert_eq!(builds, 1);
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    assert!(!first.columns.is_empty());
    assert_eq!(first.widths.len(), first.columns.len());
    assert_eq!(first.offsets.len(), first.columns.len());
    // Width change rebuilds.
    let narrower = cache.get_or_build(
        (list.instance_id(), list.layout_revision(), 500.0f32.to_bits()),
        || {
            builds += 1;
            view_cache::build_list_table_layout(&list.model, 500.0)
        },
    );
    assert_eq!(builds, 2);
    assert!(!std::sync::Arc::ptr_eq(&first, &narrower));
    // Settings changes bump the layout revision and rebuild even at same width.
    let before_rev = list.layout_revision();
    let mut settings = list.settings();
    settings.hidden_columns.push(
        list.columns()
            .first()
            .map(|c| c.key.clone())
            .expect("column"),
    );
    list.apply_settings(&settings);
    assert_eq!(list.layout_revision(), before_rev + 1);
    let hidden = cache.get_or_build(
        (
            list.instance_id(),
            list.layout_revision(),
            784.0f32.to_bits(),
        ),
        || {
            builds += 1;
            view_cache::build_list_table_layout(&list.model, 784.0)
        },
    );
    assert_eq!(builds, 3);
    assert_eq!(hidden.columns.len() + 1, first.columns.len());
}

#[test]
fn marked_filter_cache_reuses_indices_until_marks_or_base_change() {
    let rows: Vec<ListRow> = (0..6)
        .map(|i| ListRow {
            key: format!("{:08}", i),
            date: String::new(),
            posted: false,
            description: format!("Товар {}", i),
            marked: i % 2 == 0,
            values: BTreeMap::new(),
        })
        .collect();
    let base = std::sync::Arc::new((0..rows.len()).collect::<Vec<usize>>());
    let mut cache = view_cache::MarkedFilterCache::default();
    let mut builds = 0usize;
    let hash1 = view_cache::marked_rows_fingerprint(&rows);
    let first = cache.get_or_build(7, &base, hash1, || {
        builds += 1;
        base.iter()
            .copied()
            .filter(|&i| rows[i].marked)
            .collect()
    });
    assert_eq!(*first, vec![0, 2, 4]);
    let second = cache.get_or_build(7, &base, hash1, || {
        builds += 1;
        Vec::new()
    });
    assert_eq!(builds, 1);
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    // A changed marked flag changes the fingerprint and rebuilds.
    let mut rows2 = rows.clone();
    rows2[1].marked = true;
    let hash2 = view_cache::marked_rows_fingerprint(&rows2);
    assert_ne!(hash1, hash2);
    let third = cache.get_or_build(7, &base, hash2, || {
        builds += 1;
        base.iter()
            .copied()
            .filter(|&i| rows2[i].marked)
            .collect()
    });
    assert_eq!(builds, 2);
    assert_eq!(*third, vec![0, 1, 2, 4]);
    // A different shared base vector (even same length/marks) rebuilds.
    let base2 = std::sync::Arc::new((0..rows2.len()).collect::<Vec<usize>>());
    let fourth = cache.get_or_build(7, &base2, hash2, || {
        builds += 1;
        base2
            .iter()
            .copied()
            .filter(|&i| rows2[i].marked)
            .collect()
    });
    assert_eq!(builds, 3);
    assert!(!std::sync::Arc::ptr_eq(&third, &fourth));
}

#[test]
fn keyed_cache_reuses_value_and_invalidates_on_key_change() {
    let mut cache: view_cache::KeyedCache<u64, String> = view_cache::KeyedCache::default();
    let mut builds = 0usize;
    let a = cache.get_or_build(1, || {
        builds += 1;
        "one".to_string()
    });
    let b = cache.get_or_build(1, || {
        builds += 1;
        "other".to_string()
    });
    assert_eq!(builds, 1);
    assert!(std::rc::Rc::ptr_eq(&a, &b));
    assert_eq!(*a, "one");
    let c = cache.get_or_build(2, || {
        builds += 1;
        "two".to_string()
    });
    assert_eq!(builds, 2);
    assert_eq!(*c, "two");
    cache.invalidate();
    let d = cache.get_or_build(2, || {
        builds += 1;
        "two again".to_string()
    });
    assert_eq!(builds, 3);
    assert_eq!(*d, "two again");
}

#[test]
fn generic_item_view_cache_reuses_prepared_data_until_item_changes() {
    let mut app = demo_app_with_list("Номенклатура");
    assert!(app.begin_catalog_gui(None));
    let ctx = egui::Context::default();
    let draw = |app: &mut App| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        };
        run_pass_clear(&ctx, input, |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_generic_item(
                &p,
                egui::pos2(0.0, -CONTENT_Y),
                800.0,
                None,
                false,
                1.0,
            );
        });
    };
    draw(&mut app);
    let first = app.item_view_cache.clone().expect("item view cache");
    draw(&mut app);
    let second = app.item_view_cache.clone().expect("item view cache");
    assert!(
        std::rc::Rc::ptr_eq(&first, &second),
        "unchanged item must reuse the prepared display cache"
    );
    // A field edit changes the fingerprint and rebuilds the cache.
    {
        let item = app.session.item.as_mut().unwrap();
        let _ = item.set_field("Наименование", Value::String("Изменённый товар".into()));
        item.dirty = true;
    }
    let old_fp = first.fingerprint;
    draw(&mut app);
    let third = app.item_view_cache.clone().expect("item view cache");
    assert!(!std::rc::Rc::ptr_eq(&second, &third));
    assert_ne!(third.fingerprint, old_fp);
    // A width change also rebuilds the layout-dependent parts.
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(900.0, 700.0),
        )),
        ..Default::default()
    };
    run_pass_clear(&ctx, input, |ctx| {
        let p = ctx.layer_painter(egui::LayerId::background());
        app.draw_generic_item(
            &p,
            egui::pos2(0.0, -CONTENT_Y),
            640.0,
            None,
            false,
            2.0,
        );
    });
    let fourth = app.item_view_cache.clone().expect("item view cache");
    assert!(!std::rc::Rc::ptr_eq(&third, &fourth));
    assert_eq!(fourth.width_bits, 640.0f32.to_bits());
}

#[test]
fn list_view_cache_reuses_filtered_indices_and_tracks_refresh_and_search_changes() {
    let mut app = demo_app_with_list("Номенклатура");
    let mut list = ListForm::open(&app.session.db, "Номенклатура").unwrap();
    list.search = "000000001".into();
    let first = list.filtered_indices_view();
    let second = list.filtered_indices_view();
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    // Changing the search invalidates.
    list.search = "000000002".into();
    let third = list.filtered_indices_view();
    assert!(!std::sync::Arc::ptr_eq(&second, &third));
    // A refresh bumps the row revision and rebuilds the view cache.
    list.refresh(&app.session.db);
    let fourth = list.filtered_indices_view();
    assert!(!std::sync::Arc::ptr_eq(&third, &fourth));
    // The full content-checked API still notices direct row mutations even
    // after the fast view cache was populated.
    list.search.clear();
    let _ = list.filtered_indices_view();
    if let Some(row) = list.rows.first_mut() {
        row.description = "Совершенно другое наименование".into();
    }
    list.search = "совершенно другое".into();
    let safe = list.filtered_indices();
    assert_eq!(*safe, vec![0]);
}

#[test]
fn object_editor_tab_content_is_cached_per_object_tab_and_revision() {
    let mut app = designer_app_with_demo();
    assert!(app.open_object_editor("Номенклатура", Some(ObjTabId::Data)));
    let ctx = egui::Context::default();
    let draw = |app: &mut App| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1200.0, 800.0),
            )),
            ..Default::default()
        };
        let work = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 800.0));
        run_pass_clear(&ctx, input, |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_object_editor(&p, work, ctx, None, 1.0);
        });
    };
    draw(&mut app);
    let key1 = designer_object_editor::TabCacheKey {
        object: app.editor_object.clone(),
        tab: ObjTabId::Data,
        sig: app.tree_rows_signature(),
        revision: app.project_revision,
    };
    let cached1 = app.editor_tab_cache.cached(&key1);
    assert!(cached1.is_some(), "tab content must be cached after a frame");
    draw(&mut app);
    let cached2 = app.editor_tab_cache.cached(&key1);
    assert!(cached2.is_some());
    assert!(std::rc::Rc::ptr_eq(
        &cached1.unwrap(),
        &cached2.unwrap()
    ));
    // Any project edit invalidates the cached tab content.
    app.refresh_project_view();
    let key2 = designer_object_editor::TabCacheKey {
        object: app.editor_object.clone(),
        tab: ObjTabId::Data,
        sig: app.tree_rows_signature(),
        revision: app.project_revision,
    };
    assert_ne!(key1, key2);
    assert!(app.editor_tab_cache.cached(&key2).is_none());
    draw(&mut app);
    assert!(app.editor_tab_cache.cached(&key2).is_some());
    assert!(app.editor_tab_cache.cached(&key1).is_none());
}

#[test]
fn home_blocks_signature_tracks_data_changes_and_page_cache_matches_direct_build() {
    let cfg = test_enterprise_config();
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::with_db(remove_1c::core::Db::new(cfg));
    app.reset_enterprise_shell();
    app.confirm_ent_login(0);
    let shell = app.enterprise_shell.as_ref().expect("shell");
    let sig1 = home_blocks_signature(&app.session.db, &shell.sections);
    let direct = home_blocks(&app.session.db, &shell.sections);
    let cached = app
        .ent_home_cache
        .get_or_build(sig1, || home_blocks(&app.session.db, &shell.sections));
    assert_eq!(cached.len(), direct.len());
    for (a, b) in cached.iter().zip(direct.iter()) {
        assert_eq!(a.title, b.title);
        assert_eq!(a.items.len(), b.items.len());
    }
    // Adding a data map entry changes the signature and invalidates the cache.
    app.session
        .db
        .catalogs
        .entry("НовыйСправочник".into())
        .or_default();
    let shell = app.enterprise_shell.as_ref().unwrap();
    let sig2 = home_blocks_signature(&app.session.db, &shell.sections);
    assert_ne!(sig1, sig2);
    // Page cache matches the direct builder.
    let name = app
        .session
        .db
        .config
        .objects
        .first()
        .map(|o| o.name.clone())
        .expect("object");
    let page = build_ent_page_cache(&app.session.db, &name);
    let cached_page = app
        .ent_page_cache
        .get_or_build(name.clone(), || build_ent_page_cache(&app.session.db, &name));
    assert_eq!(cached_page.attr_count, page.attr_count);
    assert_eq!(cached_page.forms.len(), page.forms.len());
    assert_eq!(cached_page.module, page.module);
    assert_eq!(cached_page.procedures, page.procedures);
}

#[test]
fn enterprise_search_results_cached_matches_direct_search() {
    let cfg = test_enterprise_config();
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::with_db(remove_1c::core::Db::new(cfg));
    app.reset_enterprise_shell();
    app.confirm_ent_login(0);
    {
        let shell = app.enterprise_shell.as_mut().unwrap();
        shell.search_open = true;
        shell.search_query = "Банк".into();
    }
    let direct = app.ent_search_results();
    assert!(!direct.is_empty());
    let cached = app.ent_search_results_cached();
    assert_eq!(cached, direct);
    // Same query again reuses the cache (same results).
    assert_eq!(app.ent_search_results_cached(), direct);
    // Query change recomputes.
    app.enterprise_shell.as_mut().unwrap().search_query = "Касса".into();
    let changed = app.ent_search_results_cached();
    assert_eq!(changed, app.ent_search_results());
}

#[test]
fn apply_summary_of_an_empty_report_says_nothing_changed() {
    assert_eq!(apply_summary(&ApplyReport::default()), "изменений нет");
}

#[test]
fn apply_summary_counts_objects_attributes_and_metadata() {
    let mut report = ApplyReport::default();
    report.migration = MigrationPlan {
        added_objects: vec!["Справочник1".into()],
        removed_objects: vec![("Справочник2".into(), 0)],
        added_attributes: vec![("Справочник1".into(), "Реквизит1".into())],
        removed_attributes: vec![("Справочник2".into(), "Реквизит2".into())],
        dropped_posting_rules: 1,
        ..Default::default()
    };
    report.changed_objects = vec!["Документ1".into()];
    report.changed_attributes = vec![("Документ1".into(), "Сумма".into())];
    report.applied_modules = 2;
    report.applied_forms = 3;
    let summary = apply_summary(&report);
    for part in [
        "добавлено объектов: 1",
        "удалено объектов: 1",
        "изменено объектов: 1",
        "добавлено реквизитов: 1",
        "удалено реквизитов: 1",
        "изменено реквизитов: 1",
        "модулей: 2",
        "форм: 3",
        "правил проведения удалено: 1",
    ] {
        assert!(summary.contains(part), "{:?} missing {:?}", summary, part);
    }
}

#[test]
fn apply_summary_reports_objects_kept_by_a_merge() {
    let mut report = ApplyReport::default();
    report.kept_objects = 4;
    let summary = apply_summary(&report);
    assert!(summary.contains("оставлено объектов: 4"), "{:?}", summary);
}

#[test]
fn apply_mode_defaults_to_merge_only_for_a_smaller_project() {
    assert_eq!(default_apply_mode(2, 5), ApplyMode::Merge);
    assert_eq!(default_apply_mode(5, 5), ApplyMode::Full);
    assert_eq!(default_apply_mode(6, 5), ApplyMode::Full);
}

#[test]
fn model_object_count_covers_objects_and_registers() {
    use remove_1c::designer::model::AccKind;
    let mut model = ConfigModel::new("М", "М");
    assert_eq!(model_object_count(&model), 0);
    model.add_catalog("Спр", "Спр").unwrap();
    model.add_document("Док", "Док").unwrap();
    model
        .add_accumulation_register("РегН", "РегН", AccKind::Balances)
        .unwrap();
    model.add_information_register("РегС", "РегС", false).unwrap();
    assert_eq!(model_object_count(&model), 4);
}

#[test]
fn apply_mode_rows_fit_between_the_name_and_the_buttons() {
    let r = apply_confirm_rects(egui::pos2(0.0, 0.0), 1000.0, 600.0);
    for row in [r.merge, r.full] {
        assert!(row.top() >= r.dlg.top(), "{:?}", row);
        assert!(row.bottom() <= r.dlg.bottom(), "{:?}", row);
    }
    assert!(r.merge.bottom() <= r.full.top());
    assert!(r.full.bottom() < r.yes.top());
    // The measured button size is unchanged.
    assert_eq!((r.yes.width(), r.yes.height()), (69.0, 27.0));
    assert!(r.merge.left() > r.dlg.left());
    assert!(r.merge.right() < r.dlg.right());
}

#[test]
fn apply_preview_shows_summary_and_the_destructive_warning() {
    let preview = ApplyPreview {
        summary: "Удалено объектов: 1\nУдалено реквизитов: 2".into(),
        destructive: true,
        error: None,
    };
    let lines = apply_preview_lines(&preview, false);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], ("Удалено объектов: 1".to_string(), false));
    assert_eq!(lines[1], ("Удалено реквизитов: 2".to_string(), false));
    assert_eq!(
        lines[2],
        (
            "Есть разрушительные изменения: данные могут быть потеряны".to_string(),
            true
        )
    );
}

#[test]
fn apply_preview_armed_turns_the_warning_into_a_confirmation() {
    let preview = ApplyPreview {
        summary: "Удалено объектов: 1".into(),
        destructive: true,
        error: None,
    };
    let lines = apply_preview_lines(&preview, true);
    assert_eq!(
        lines.last(),
        Some(&("Подтвердите разрушительные изменения".to_string(), true))
    );
}

#[test]
fn apply_preview_error_is_red_and_disables_yes() {
    let preview = ApplyPreview {
        summary: String::new(),
        destructive: false,
        error: Some("неизвестный вид объекта".into()),
    };
    assert_eq!(
        apply_preview_lines(&preview, false),
        vec![("Ошибка: неизвестный вид объекта".to_string(), true)]
    );
    assert_eq!(apply_yes_action(&preview, false), ApplyYes::Ignore);
    assert_eq!(apply_yes_action(&preview, true), ApplyYes::Ignore);
}

#[test]
fn apply_yes_arms_a_destructive_apply_before_it_runs() {
    let safe = ApplyPreview {
        summary: "Добавлено объектов: 1".into(),
        destructive: false,
        error: None,
    };
    assert_eq!(apply_yes_action(&safe, false), ApplyYes::Apply);
    let destructive = ApplyPreview {
        summary: "Удалено объектов: 1".into(),
        destructive: true,
        error: None,
    };
    assert_eq!(apply_yes_action(&destructive, false), ApplyYes::Arm);
    assert_eq!(apply_yes_action(&destructive, true), ApplyYes::Apply);
}

#[test]
fn apply_dialog_grows_for_the_preview_without_moving_buttons_or_rows() {
    let base = apply_confirm_rects(egui::pos2(0.0, 0.0), 1000.0, 600.0);
    let r = apply_confirm_rects_for_lines(egui::pos2(0.0, 0.0), 1000.0, 600.0, 8);
    // Width, mode rows and button size keep the measured geometry.
    assert_eq!(r.dlg.width(), 340.0);
    assert_eq!((r.yes.width(), r.yes.height()), (69.0, 27.0));
    assert_eq!(r.merge.top() - r.dlg.top(), base.merge.top() - base.dlg.top());
    assert_eq!(r.full.top() - r.dlg.top(), base.full.top() - base.dlg.top());
    // Buttons sit below the tallest preview block.
    let preview_bottom =
        r.dlg.top() + APPLY_PREVIEW_TOP + 8.0 * APPLY_PREVIEW_LINE_H;
    assert!(preview_bottom + APPLY_PREVIEW_GAP <= r.yes.top());
    assert!(r.yes.bottom() <= r.dlg.bottom());
}

#[test]
fn apply_saves_the_project_only_when_it_has_a_path() {
    let mut project = Project::new(ConfigModel::new("Моя конфигурация", ""));
    assert!(!save_project_after_apply(&project));
    project.path = Some(PathBuf::from("configuration.txt"));
    assert!(save_project_after_apply(&project));
}

#[test]
fn element_tree_icon_maps_known_kinds_and_falls_back() {
    assert_eq!(element_tree_icon("field"), TreeIcon::Attr);
    assert_eq!(element_tree_icon("table"), TreeIcon::Tabs);
    assert_eq!(element_tree_icon("group"), TreeIcon::Forms);
    assert_eq!(element_tree_icon("some-new-kind"), TreeIcon::Common);
}

#[test]
fn form_element_keys_nest_under_their_form() {
    let form = "obj:Номенклатура:form:ФормаЭлемента";
    assert_eq!(
        form_element_tree_key(form, "Код"),
        "obj:Номенклатура:form:ФормаЭлемента:elem:Код"
    );
}

#[test]
fn form_kind_choices_keep_an_unknown_kind_last() {
    assert_eq!(
        form_kind_choices(&DFormKind::List),
        vec![DFormKind::Item, DFormKind::List, DFormKind::Choice]
    );
    let other = form_kind_choices(&DFormKind::Other("wizard".into()));
    assert_eq!(other.len(), 4);
    assert_eq!(other.last(), Some(&DFormKind::Other("wizard".into())));
}

// -- creating and deleting metadata objects ------------------------------

fn next_name(kind: NewObjectKind, model: &ConfigModel) -> String {
    unique_name(kind.base_name(), &kind.taken_names(model))
}

#[test]
fn new_object_default_names_skip_taken_names_per_kind() {
    let mut model = ConfigModel::new("М", "М");
    assert_eq!(next_name(NewObjectKind::Catalog, &model), "Справочник1");
    model.add_catalog("Справочник1", "").unwrap();
    assert_eq!(next_name(NewObjectKind::Catalog, &model), "Справочник2");
    // Other kinds keep their own prefix and numbering.
    assert_eq!(next_name(NewObjectKind::Document, &model), "Документ1");
    assert_eq!(
        next_name(NewObjectKind::AccumulationRegister, &model),
        "РегистрНакопления1"
    );
    assert_eq!(
        next_name(NewObjectKind::InformationRegister, &model),
        "РегистрСведений1"
    );
}

#[test]
fn add_object_fills_the_matching_collection_with_defaults() {
    let mut model = ConfigModel::new("М", "М");
    add_object(&mut model, NewObjectKind::Catalog, "Справочник1").unwrap();
    add_object(&mut model, NewObjectKind::Document, "Документ1").unwrap();
    add_object(
        &mut model,
        NewObjectKind::AccumulationRegister,
        "РегистрНакопления1",
    )
    .unwrap();
    add_object(
        &mut model,
        NewObjectKind::InformationRegister,
        "РегистрСведений1",
    )
    .unwrap();
    assert_eq!(model.catalog("Справочник1").unwrap().synonym, "Справочник1");
    assert_eq!(
        model
            .accumulation_register("РегистрНакопления1")
            .unwrap()
            .kind,
        AccKind::Balances
    );
    assert!(!model
        .information_register("РегистрСведений1")
        .unwrap()
        .periodic);
    assert_eq!(model_object_count(&model), 4);
    // A duplicate name is rejected by the model and reported to the GUI.
    assert!(matches!(
        add_object(&mut model, NewObjectKind::Catalog, "Справочник1"),
        Err(ModelError::DuplicateName { .. })
    ));
}

#[test]
fn new_object_is_revealed_and_selected() {
    let (key, expand) = created_object_keys(NewObjectKind::Document, "Документ1");
    assert_eq!(key, "obj:Документ1");
    assert_eq!(
        expand,
        vec![
            "root".to_string(),
            "folder:Документы".to_string(),
            "obj:Документ1".to_string()
        ]
    );
}

#[test]
fn remove_object_drops_it_with_its_children() {
    use remove_1c::designer::model::FormDef;
    let mut model = ConfigModel::new("М", "М");
    model.add_catalog("Справочник1", "Справочник1").unwrap();
    let object = ObjectRef::catalog("Справочник1");
    model
        .add_attribute(&object, AttrDef::new("Реквизит1", "", DType::String))
        .unwrap();
    model
        .add_form(&object, FormDef::new("Форма1", "", DFormKind::Item))
        .unwrap();
    model.add_document("Документ1", "Документ1").unwrap();

    remove_object(&mut model, &ObjectKind::Catalog, "Справочник1").unwrap();
    assert!(model.catalog("Справочник1").is_none());
    assert!(model.document("Документ1").is_some());
    // Removing it again reports the missing object.
    assert!(matches!(
        remove_object(&mut model, &ObjectKind::Catalog, "Справочник1"),
        Err(ModelError::NotFound { .. })
    ));
    // Kinds outside the editable model are not removable.
    assert!(remove_object(&mut model, &ObjectKind::Report, "Отчет1").is_err());
}

#[test]
fn selected_object_only_resolves_object_rows() {
    let mut model = ConfigModel::new("М", "М");
    model.add_catalog("Справочник1", "").unwrap();
    model.add_information_register("РегистрСведений1", "", false).unwrap();
    assert_eq!(
        selected_object(&model, "obj:Справочник1"),
        Some((ObjectKind::Catalog, "Справочник1".into()))
    );
    assert_eq!(
        selected_object(&model, "obj:РегистрСведений1"),
        Some((ObjectKind::InformationRegister, "РегистрСведений1".into()))
    );
    // Child rows and branch/root rows are not deletable objects.
    assert_eq!(selected_object(&model, "obj:Справочник1:attr:Реквизит1"), None);
    assert_eq!(selected_object(&model, "folder:Справочники"), None);
    assert_eq!(selected_object(&model, "root"), None);
    assert_eq!(selected_object(&model, "obj:НетТакого"), None);
}

#[test]
fn delete_prompt_names_the_kind_and_object() {
    assert_eq!(
        delete_object_prompt(&ObjectKind::Catalog, "Номенклатура"),
        "Удалить справочник Номенклатура?"
    );
    assert_eq!(
        delete_object_prompt(&ObjectKind::InformationRegister, "Курсы"),
        "Удалить регистр сведений Курсы?"
    );
}

#[test]
fn actions_menu_enables_delete_only_for_a_selected_object() {
    let rows = designer_action_rows(false);
    // Four create commands, a separator, delete and load form extensions.
    assert_eq!(rows.len(), 7);
    assert!(matches!(
        rows.get(5),
        Some(DesignerMenuRow::Action(DesignerAction::Delete, _, false))
    ));
    assert!(matches!(
        rows.get(6),
        Some(DesignerMenuRow::Action(DesignerAction::LoadFormExtensions, _, true))
    ));
    let rows = designer_action_rows(true);
    assert!(matches!(
        rows.get(5),
        Some(DesignerMenuRow::Action(DesignerAction::Delete, _, true))
    ));
    let adds: Vec<NewObjectKind> = rows
        .iter()
        .filter_map(|row| match row {
            DesignerMenuRow::Action(DesignerAction::Add(kind), _, true) => Some(*kind),
            _ => None,
        })
        .collect();
    assert_eq!(adds, NewObjectKind::ALL.to_vec());
}

// -- enterprise interface driven by the configuration --------------------

#[test]
fn enterprise_commands_follow_configuration_and_keep_demo_order() {
    let session = Session::new();
    let commands = enterprise_commands(&session.db.config);
    assert_eq!(
        commands
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Заказы", "Номенклатура", "ОстаткиТоваров"]
    );
    assert_eq!(commands[0].kind, EnterpriseObjectKind::Document);
    assert_eq!(commands[1].kind, EnterpriseObjectKind::Catalog);
    assert_eq!(commands[2].kind, EnterpriseObjectKind::Register);
    assert_eq!(commands[0].title, "Заказы");
}

#[test]
fn object_kinds_map_to_commands_and_list_screens() {
    assert_eq!(
        object_command_kind(&ObjectKind::Catalog),
        Some(EnterpriseObjectKind::Catalog)
    );
    assert_eq!(
        object_command_kind(&ObjectKind::Document),
        Some(EnterpriseObjectKind::Document)
    );
    assert_eq!(
        object_command_kind(&ObjectKind::AccumulationRegister),
        Some(EnterpriseObjectKind::Register)
    );
    assert_eq!(
        object_command_kind(&ObjectKind::InformationRegister),
        Some(EnterpriseObjectKind::Register)
    );
    // Reports are not enterprise commands.
    assert_eq!(object_command_kind(&ObjectKind::Report), None);
    assert_eq!(list_screen(&ObjectKind::Document), ListScreen::Documents);
    assert_eq!(list_screen(&ObjectKind::Catalog), ListScreen::Catalogs);
    assert_eq!(
        list_screen(&ObjectKind::AccumulationRegister),
        ListScreen::Registers
    );
}

#[test]
fn command_links_keep_the_measured_band_geometry() {
    // Demo text widths: Заказы 44px, Номенклатура 86px.
    let xs = layout_command_links(&[44.0, 86.0]);
    assert_eq!(xs, vec![18.0, 86.0]);
    // A third link follows the same 24px gap.
    assert_eq!(layout_command_links(&[44.0, 86.0, 100.0])[2], 196.0);
}

#[test]
fn command_selection_finds_the_clicked_link() {
    let rects = vec![
        (
            egui::Rect::from_min_size(egui::pos2(18.0, 114.0), egui::vec2(44.0, 22.0)),
            EnterpriseCommand {
                name: "Заказы".into(),
                title: "Заказы".into(),
                kind: EnterpriseObjectKind::Document,
            },
        ),
        (
            egui::Rect::from_min_size(egui::pos2(86.0, 114.0), egui::vec2(86.0, 22.0)),
            EnterpriseCommand {
                name: "Номенклатура".into(),
                title: "Номенклатура".into(),
                kind: EnterpriseObjectKind::Catalog,
            },
        ),
    ];
    assert_eq!(
        command_at(&rects, egui::pos2(30.0, 120.0)).map(|c| c.name.as_str()),
        Some("Заказы")
    );
    assert_eq!(
        command_at(&rects, egui::pos2(100.0, 120.0)).map(|c| c.name.as_str()),
        Some("Номенклатура")
    );
    assert_eq!(command_at(&rects, egui::pos2(10.0, 120.0)), None);
    assert_eq!(command_at(&rects, egui::pos2(300.0, 120.0)), None);
}

#[test]
fn list_columns_come_from_the_form_model_table() {
    let session = Session::new();
    let form = remove_1c::forms::ListForm::open(&session.db, "Заказы").unwrap();
    assert_eq!(
        list_columns(&form.model),
        vec!["Дата", "Номер", "Проведен", "Комментарий"]
    );
}

#[test]
fn enterprise_write_persists_snapshot_and_initialize_restores_it() {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dir = std::env::temp_dir().join(format!(
        "remove1c-snap-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let fake_base = dir.join("FakeBase.dt");
    // Simulate the enterprise write handler: seeded demo + new document written.
    let mut app = App::blank();
    app.session = Session::new();
    app.session.seed_gui_demo();
    app.session.apply_op("enterprise.openSection", "", "Заказы");
    app.create_doc_gui();
    assert!(app.session.item.is_some(), "document item form opens");
    app.session.item_add_row("Товары").unwrap();
    app.session
        .item_set_cell("Товары", 0, "Номенклатура", Value::String("Демо-товар".into()))
        .unwrap();
    app.session
        .item_set_cell("Товары", 0, "Цена", Value::Number(5.0))
        .unwrap();
    app.session.write_item().unwrap();
    let before = app
        .session
        .db
        .documents
        .get("Заказы")
        .map(|d| d.len())
        .unwrap_or(0);
    assert!(before >= 3, "two seeded docs + the written one, got {}", before);

    // Persist through the same helper the GUI write handlers call.
    let work = remove_1c::startup::work_dir_for(&fake_base);
    std::fs::create_dir_all(&work).unwrap();
    let snap = work.join("data.snapshot");
    let _ = std::fs::remove_file(&snap);
    app.data_snapshot_path = Some(snap.clone());
    app.persist_data_snapshot();
    assert!(snap.exists(), "data.snapshot must appear after write_item");
    let text = std::fs::read_to_string(&snap).unwrap();
    assert!(text.starts_with("remove1c-data-snapshot 1"));

    // A fresh App initialized for the same base path restores the snapshot
    // (the work dir is derived from source_path inside initialize).
    let mut restored = App::blank();
    restored.source_path = Some(fake_base.to_string_lossy().into_owned());
    restored.initialize(Session::new(), false, None);
    assert_eq!(
        restored.data_snapshot_path.as_deref(),
        Some(snap.as_path()),
        "enterprise initialize must attach the work-dir snapshot"
    );
    assert_eq!(
        restored.enterprise_state_path.as_deref(),
        Some(work.join("enterprise_state.txt").as_path()),
        "enterprise initialize must attach the work-dir favorites/history file"
    );
    let after = restored
        .session
        .db
        .documents
        .get("Заказы")
        .map(|d| d.len())
        .unwrap_or(0);
    assert_eq!(after, before, "snapshot overlay restores written documents");
    assert!(
        restored
            .session
            .db
            .document("Заказы", "00000003")
            .is_some(),
        "the newly written document number survives the round-trip"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&work);
}

fn demo_app_with_list(object: &str) -> App {
    let mut app = App::blank();
    app.session = Session::new();
    app.session.seed_gui_demo();
    let (ok, detail) = app.session.apply_op("enterprise.openSection", "", object);
    assert!(ok, "openSection {} failed: {}", object, detail);
    app.doc_sel = 0;
    app.cat_sel = 0;
    app
}

#[test]
fn doclist_menu_actions_mark_unpost_refresh_copy_and_open() {
    let mut app = demo_app_with_list("Заказы");
    // mark / unmark the selected document
    app.activate_menu_item(MAct::ToggleMark, 1.0);
    assert!(app.session.db.document("Заказы", "00000001").unwrap().marked);
    app.activate_menu_item(MAct::ToggleMark, 2.0);
    assert!(!app.session.db.document("Заказы", "00000001").unwrap().marked);
    // post + unpost the selected document
    app.activate_menu_item(MAct::Post, 3.0);
    assert!(app.session.db.document("Заказы", "00000001").unwrap().posted);
    app.activate_menu_item(MAct::Unpost, 4.0);
    assert!(!app.session.db.document("Заказы", "00000001").unwrap().posted);
    // edit opens the item form
    app.activate_menu_item(MAct::EditDoc, 5.0);
    assert!(app.session.item.is_some());
    assert_eq!(app.session.item.as_ref().unwrap().number, "00000001");
    // show in list closes the item and refreshes the list
    app.activate_menu_item(MAct::ShowInList, 6.0);
    assert!(app.session.item.is_none());
    assert_eq!(app.doc_rows().len(), 2);
    // copy creates a new unnumbered document with the same lines
    app.doc_sel = 0;
    app.activate_menu_item(MAct::CopyDoc, 7.0);
    let copy = app.session.item.as_ref().expect("copy item form");
    assert!(copy.is_new);
    assert_eq!(copy.table_rows("Товары").len(), 1);
    app.activate_menu_item(MAct::ShowInList, 8.0);
    // refresh keeps the list usable
    app.activate_menu_item(MAct::RefreshList, 9.0);
    assert_eq!(app.doc_rows().len(), 2);
    // find focuses the search field
    app.activate_menu_item(MAct::Find, 10.0);
    assert!(app.doc_search_focus);
}

#[test]
fn tabular_menu_actions_add_copy_delete_and_move_rows() {
    let mut app = demo_app_with_list("Заказы");
    app.activate_menu_item(MAct::EditDoc, 1.0);
    let form = app.session.item.as_ref().unwrap();
    assert_eq!(form.table_rows("Товары").len(), 1);
    app.line_sel = 0;
    app.activate_menu_item(MAct::CopyRow, 2.0);
    assert_eq!(
        app.session.item.as_ref().unwrap().table_rows("Товары").len(),
        2
    );
    assert_eq!(app.line_sel, 1);
    let second_nom = app.session.item.as_ref().unwrap().table_rows("Товары")[1]
        .get("Номенклатура")
        .cloned();
    assert!(matches!(second_nom, Some(Value::String(_))));
    // move the copied row up
    app.activate_menu_item(MAct::MoveRowUp, 3.0);
    assert_eq!(app.line_sel, 0);
    // delete it
    app.activate_menu_item(MAct::DeleteRow, 4.0);
    assert_eq!(
        app.session.item.as_ref().unwrap().table_rows("Товары").len(),
        1
    );
    app.activate_menu_item(MAct::Add, 5.0);
    assert_eq!(
        app.session.item.as_ref().unwrap().table_rows("Товары").len(),
        2
    );
}

#[test]
fn catalog_menu_actions_mark_copy_edit_and_delete() {
    let mut app = demo_app_with_list("Номенклатура");
    let initial = app.session.list.as_ref().unwrap().rows.len();
    assert!(initial >= 2);
    app.cat_sel = 0;
    let code = app.session.list.as_ref().unwrap().rows[0].key.clone();
    // mark toggles the item flag
    app.activate_menu_item(MAct::ToggleMark, 1.0);
    assert!(app.session.db.catalog_item("Номенклатура", &code).unwrap().marked);
    let marked = app.session.list.as_ref().unwrap().rows[0].marked;
    assert!(marked, "reloaded list shows the marked flag");
    app.activate_menu_item(MAct::ToggleMark, 2.0);
    assert!(!app.session.db.catalog_item("Номенклатура", &code).unwrap().marked);
    // edit opens the catalog item
    app.cat_sel = 0;
    app.activate_menu_item(MAct::EditDoc, 3.0);
    assert!(app.session.item.is_some());
    assert_eq!(app.session.item.as_ref().unwrap().number, code);
    // copy opens a new catalog item with "(копия)" in the name
    app.activate_menu_item(MAct::CopyDoc, 4.0);
    let copy = app.session.item.as_ref().unwrap();
    assert!(copy.is_new);
    let copied_name = copy
        .fields
        .get("Наименование")
        .map(|v| v.to_1c_string())
        .unwrap_or_default();
    assert!(copied_name.ends_with("(копия)"), "got {}", copied_name);
    app.activate_menu_item(MAct::ShowInList, 5.0);
    // delete removes the selected item from the database
    app.cat_sel = 0;
    let code2 = app.session.list.as_ref().unwrap().rows[0].key.clone();
    app.activate_menu_item(MAct::DeleteDoc, 6.0);
    assert!(app.session.db.catalog_item("Номенклатура", &code2).is_none());
    assert_eq!(app.session.list.as_ref().unwrap().rows.len(), initial - 1);
    // search filters the catalog list through reload_current_list
    app.doc_search = "ДТест".to_string();
    app.reload_current_list();
    let filtered = app.session.list.as_ref().unwrap().filtered_rows();
    assert_eq!(filtered.len(), 1);
    assert!(app.session
        .list
        .as_ref()
        .unwrap()
        .rows[filtered[0]]
        .description
        .contains("ДТест"));
}

fn designer_app_with_demo() -> App {
    let mut app = App::blank();
    app.session = Session::new();
    app.session.seed_gui_demo();
    app.mode_designer = true;
    app.ensure_project();
    app.designer_expanded.insert("root".into());
    app.designer_expanded
        .insert(format!("folder:{}", object_kind_branch(&ObjectKind::Catalog)));
    app
}

#[test]
fn object_editor_opens_by_object_key_and_jumps_to_child_tab() {
    let mut app = designer_app_with_demo();
    assert!(app.open_editor_for_key("obj:Номенклатура"));
    assert!(app.editor_open);
    assert_eq!(app.editor_object, "Номенклатура");
    assert_eq!(app.editor_page, 0);
    let tabs = obj_editor::tabs_for(app.project.as_ref().unwrap(), "Номенклатура");
    let titles: Vec<&str> = tabs.iter().map(|t| t.title).collect();
    assert_eq!(titles.first().copied(), Some("Основные"));
    assert!(titles.contains(&"Данные"));
    assert!(titles.contains(&"Формы"));
    assert_eq!(titles.len(), 15, "catalog has the 15 real 1C tabs");
    // A tree child row opens the same editor on the owning tab.
    assert!(app.open_editor_for_key("obj:Номенклатура:attr:Цена"));
    let data_page = tabs.iter().position(|t| t.id == ObjTabId::Data).unwrap();
    assert_eq!(app.editor_page, data_page);
    assert!(app.open_editor_for_key("obj:Номенклатура:form:ФормаЭлемента"));
    let forms_page = tabs.iter().position(|t| t.id == ObjTabId::Forms).unwrap();
    assert_eq!(app.editor_page, forms_page);
    // Non-object rows are not opened by the editor.
    assert!(!app.open_editor_for_key("root"));
    assert!(!app.open_editor_for_key("folder:Справочники"));
}

#[test]
fn object_editor_main_field_edit_commits_to_project_and_config() {
    let mut app = designer_app_with_demo();
    assert!(app.open_editor_for_key("obj:Номенклатура"));
    let fields = obj_editor::main_fields(app.project.as_ref().unwrap(), "Номенклатура");
    assert_eq!(fields.len(), 8);
    assert_eq!(fields[0].label, "Имя");
    let syn = fields.iter().find(|f| f.key == "synonym").unwrap();
    assert!(syn.editable);
    app.start_editor_focus(EditorFocus::Main("synonym".into()), syn.value.clone());
    app.editor_edit = "Товары и услуги".into();
    assert!(app.commit_editor_focus(1.0));
    assert!(app.editor_focus.is_none());
    let model_syn = app
        .project
        .as_ref()
        .unwrap()
        .model
        .catalog("Номенклатура")
        .unwrap()
        .synonym
        .clone();
    assert_eq!(model_syn, "Товары и услуги");
    assert!(app.project.as_ref().unwrap().dirty);
    assert_eq!(
        app.session.db.config.object("Номенклатура").unwrap().synonym,
        "Товары и услуги"
    );
    // Committing an unchanged buffer is a no-op and leaves no focus.
    app.start_editor_focus(EditorFocus::Main("synonym".into()), "Товары и услуги".into());
    assert!(app.commit_editor_focus(2.0));
    assert!(app.editor_focus.is_none());
    // Esc-like cancel: dropping the focus restores nothing to the model.
    app.start_editor_focus(EditorFocus::Main("synonym".into()), "Товары и услуги".into());
    app.editor_edit = "Черновик".into();
    app.editor_focus = None;
    app.editor_edit.clear();
    assert_eq!(
        app.project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .synonym,
        "Товары и услуги"
    );
}

#[test]
fn object_editor_renames_object_and_updates_selection() {
    let mut app = designer_app_with_demo();
    assert!(app.open_object_editor("Номенклатура", None));
    app.start_editor_focus(EditorFocus::Main("name".into()), "Номенклатура".into());
    app.editor_edit = "НоменклатураНовая".into();
    assert!(app.commit_editor_focus(1.0));
    assert_eq!(app.editor_object, "НоменклатураНовая");
    assert_eq!(app.designer_sel, "obj:НоменклатураНовая");
    let model = &app.project.as_ref().unwrap().model;
    assert!(model.catalog("Номенклатура").is_none());
    assert!(model.catalog("НоменклатураНовая").is_some());
    assert!(app.session.db.config.object("НоменклатураНовая").is_some());
}

#[test]
fn object_editor_data_and_forms_tabs_add_and_remove_rows() {
    let mut app = designer_app_with_demo();
    assert!(app.open_object_editor("Номенклатура", Some(ObjTabId::Data)));
    let attrs_before = app
        .project
        .as_ref()
        .unwrap()
        .model
        .catalog("Номенклатура")
        .unwrap()
        .attributes
        .len();
    app.run_editor_add(EditorAddAction::Attribute, 1.0);
    let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
    assert_eq!(cat.attributes.len(), attrs_before + 1);
    let new_attr = cat.attributes.last().unwrap().name.clone();
    assert!(new_attr.starts_with("Реквизит"));
    app.run_editor_remove(EditorRemoveAction::Attribute(new_attr), 2.0);
    assert_eq!(
        app.project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .attributes
            .len(),
        attrs_before
    );
    let sections_before = app
        .project
        .as_ref()
        .unwrap()
        .model
        .catalog("Номенклатура")
        .unwrap()
        .tabular_sections
        .len();
    app.run_editor_add(EditorAddAction::TabularSection, 3.0);
    let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
    assert_eq!(cat.tabular_sections.len(), sections_before + 1);
    let ts = cat.tabular_sections.last().unwrap().name.clone();
    assert!(ts.starts_with("ТабличнаяЧасть"));
    app.run_editor_add(EditorAddAction::TabularAttribute(ts.clone()), 4.0);
    let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
    let section = cat.tabular_sections.iter().find(|s| s.name == ts).unwrap();
    assert_eq!(section.attributes.len(), 1);
    let ts_attr = section.attributes[0].name.clone();
    app.run_editor_remove(EditorRemoveAction::TabularAttribute(ts.clone(), ts_attr), 5.0);
    let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
    assert!(cat.tabular_sections.iter().find(|s| s.name == ts).unwrap().attributes.is_empty());
    app.run_editor_remove(EditorRemoveAction::TabularSection(ts), 6.0);
    assert_eq!(
        app.project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .tabular_sections
            .len(),
        sections_before
    );
    // Forms tab
    assert!(app.open_object_editor("Номенклатура", Some(ObjTabId::Forms)));
    let forms_before = app
        .project
        .as_ref()
        .unwrap()
        .model
        .catalog("Номенклатура")
        .unwrap()
        .forms
        .len();
    app.run_editor_add(EditorAddAction::Form, 7.0);
    let cat = app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap();
    assert_eq!(cat.forms.len(), forms_before + 1);
    let form = cat.forms.last().unwrap().name.clone();
    app.run_editor_remove(EditorRemoveAction::Form(form), 8.0);
    assert_eq!(
        app.project
            .as_ref()
            .unwrap()
            .model
            .catalog("Номенклатура")
            .unwrap()
            .forms
            .len(),
        forms_before
    );
}

#[test]
fn object_editor_tabs_expose_real_model_data_and_table_actions() {
    let app = designer_app_with_demo();
    let project = app.project.as_ref().unwrap();
    let data = obj_editor::tab_content(project, "Номенклатура", ObjTabId::Data);
    assert!(!data.sections.is_empty(), "Данные tab must show real attributes");
    let attrs = data.sections.iter().find(|s| s.title == "Реквизиты").expect("Реквизиты section");
    assert!(attrs
        .rows
        .iter()
        .any(|r| r.cells.first().map(|c| c == "Цена").unwrap_or(false)));
    assert!(data.actions.contains(&ObjAction::AddAttribute));
    assert!(data.actions.contains(&ObjAction::RemoveAttribute));
    let row = attrs.rows.iter().find(|r| r.cells.first().map(|c| c == "Цена").unwrap_or(false)).unwrap();
    assert!(matches!(
        editor_row_remove_action(ObjTabId::Data, "Реквизиты", row),
        Some(EditorRemoveAction::Attribute(ref n)) if n == "Цена"
    ));
    let forms = obj_editor::tab_content(project, "Номенклатура", ObjTabId::Forms);
    assert!(!forms.sections.is_empty());
    assert!(forms.actions.contains(&ObjAction::AddForm));
    // Numbering tab is a real field page (Длина кода) and editable.
    let numbering = obj_editor::tab_content(project, "Номенклатура", ObjTabId::Numbering);
    assert!(numbering
        .sections
        .iter()
        .flat_map(|s| s.fields.iter())
        .any(|f| f.id == "code_length" && f.editable));
}

#[test]
fn object_editor_numbering_field_commits_and_keeps_focus_on_error() {
    let mut app = designer_app_with_demo();
    assert!(app.open_object_editor("Номенклатура", Some(ObjTabId::Numbering)));
    let before = app
        .project
        .as_ref()
        .unwrap()
        .model
        .catalog("Номенклатура")
        .unwrap()
        .code_length;
    app.start_editor_focus(
        EditorFocus::Tab { tab: ObjTabId::Numbering, field: "code_length".into() },
        before.to_string(),
    );
    assert_eq!(
        ed_selection(app.editor_caret, app.editor_sel_anchor),
        Some((0, before.to_string().chars().count())),
        "fresh focus selects the whole value for replacement"
    );
    app.editor_edit = "7".into();
    assert!(app.commit_editor_focus(1.0));
    assert_eq!(
        app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap().code_length,
        7
    );
    assert!(app.editor_sel_anchor.is_none());
    // An invalid number is rejected, the field keeps its buffer and the
    // model stays untouched (no silent save).
    app.start_editor_focus(
        EditorFocus::Tab { tab: ObjTabId::Numbering, field: "code_length".into() },
        "7".into(),
    );
    app.editor_edit = "abc".into();
    assert!(!app.commit_editor_focus(2.0));
    assert!(app.editor_focus.is_some());
    assert_eq!(app.editor_edit, "abc");
    assert_eq!(
        app.project.as_ref().unwrap().model.catalog("Номенклатура").unwrap().code_length,
        7
    );
}

#[test]
fn editor_text_ops_insert_at_caret_replace_selection_and_backspace() {
    let mut chars: Vec<char> = "Номенклатура".chars().collect();
    let mut caret = 4; // after "Номе"
    let mut anchor = None;
    ed_insert(&mut chars, &mut caret, &mut anchor, "X");
    assert_eq!(chars.iter().collect::<String>(), "НомеXнклатура");
    assert_eq!(caret, 5);
    // Select the whole value (like Ctrl+A) and type: replaces, not appends.
    anchor = Some(0);
    caret = chars.len();
    ed_insert(&mut chars, &mut caret, &mut anchor, "Товары");
    assert_eq!(chars.iter().collect::<String>(), "Товары");
    assert_eq!(caret, 6);
    assert!(anchor.is_none());
    // Selection deletion.
    anchor = Some(0);
    caret = 3;
    assert!(ed_delete_selection(&mut chars, &mut caret, &mut anchor));
    assert_eq!(chars.iter().collect::<String>(), "ары");
    assert_eq!(caret, 0);
    // Backspace in the middle deletes before the caret, not at the end.
    let mut chars: Vec<char> = "Товары".chars().collect();
    let mut caret = 3;
    let mut anchor = None;
    assert!(!ed_delete_selection(&mut chars, &mut caret, &mut anchor));
    caret -= 1;
    chars.remove(caret);
    assert_eq!(chars.iter().collect::<String>(), "Тоары");
    assert_eq!(caret, 2);
}

#[test]
fn object_editor_opens_and_applies_object_module() {
    let mut app = designer_app_with_demo();
    assert!(app.open_object_editor("Номенклатура", None));
    app.open_module_editor_for("Номенклатура");
    assert!(app.module_window_open);
    assert_eq!(app.module_object, "Номенклатура");
    app.module_buf = "Процедура ПередЗаписью(Отказ)\nКонецПроцедуры\n".to_string();
    app.apply_module(1.0);
    assert!(app.module_error.is_none());
    let saved = app
        .project
        .as_ref()
        .unwrap()
        .model
        .catalog("Номенклатура")
        .unwrap()
        .module
        .clone();
    assert_eq!(saved, app.module_buf);
    assert!(app.project.as_ref().unwrap().dirty);
    // Reopening loads the saved module text.
    app.module_window_open = false;
    app.open_module_editor_for("Номенклатура");
    assert!(app.module_buf.contains("ПередЗаписью"));
    // Unchanged module is a no-op.
    app.apply_module(2.0);
    assert!(app.module_error.is_none());

    // Preserved metadata object module read/write.
    let meta = remove_1c::meta::MetadataObject {
        name: "ПеречислениеДляТеста".into(),
        synonym: "ПеречислениеДляТеста".into(),
        kind: ObjectKind::Enumeration,
        attributes: vec![],
        tabular_sections: vec![],
        forms: vec![],
        module: "СтарыйМодуль".into(),
        posting: false,
        number_length: 0,
        number_auto: false,
        periodic: false,
    };
    let preserved = remove_1c::designer::model::PreservedObject::from_metadata(&meta)
        .expect("snapshot");
    let mut project = app.project.take().unwrap();
    project.model.preserved_objects.push(preserved);
    assert_eq!(
        object_module_source(&project, "ПеречислениеДляТеста").as_deref(),
        Some("СтарыйМодуль")
    );
    set_object_module_source(&mut project, "ПеречислениеДляТеста", "НовыйМодуль").unwrap();
    assert_eq!(
        object_module_source(&project, "ПеречислениеДляТеста").as_deref(),
        Some("НовыйМодуль")
    );
    assert!(project.dirty);
    // Unsupported object kind returns an error instead of dropping text.
    assert!(set_object_module_source(&mut project, "НетТакогоОбъекта", "X").is_err());
}

#[test]
fn text_ellipsis_fits_measured_width() {
    let ctx = egui::Context::default();
    let mut out: Option<(String, String, f32, f32)> = None;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(400.0, 200.0),
        )),
        ..Default::default()
    };
    let mut frame_out = ctx.run_ui(input, |ui| {
        let p = ui.painter();
        let full = fit_text_ellipsis(p, "Коротко", 400.0);
        let cut = fit_text_ellipsis(p, "ОченьДлинноеИмяРеквизитаКотороеНеПомещается", 80.0);
        let font = egui::FontId::proportional(13.0);
        let w_cut = p
            .layout_no_wrap(cut.clone(), font.clone(), egui::Color32::BLACK)
            .size()
            .x;
        let w_full = p
            .layout_no_wrap(
                "ОченьДлинноеИмяРеквизитаКотороеНеПомещается".to_string(),
                font,
                egui::Color32::BLACK,
            )
            .size()
            .x;
        out = Some((full, cut, w_cut, w_full));
    });
    frame_out.textures_delta.clear();
    let (full, cut, w_cut, w_full) = out.expect("one frame was laid out");
    assert_eq!(full, "Коротко");
    assert!(cut.ends_with('…'));
    assert!(w_cut <= 80.0, "cut width {} > 80", w_cut);
    assert!(w_full > 80.0);
}

#[test]
fn designer_tree_rows_are_cached_between_frames_and_invalidated_by_model() {
    let mut app = designer_app_with_demo();
    app.designer_expanded.insert("obj:Номенклатура".into());
    let a = app.designer_rows_cached();
    let b = app.designer_rows_cached();
    assert!(std::rc::Rc::ptr_eq(&a, &b), "unchanged state reuses the cached rows");
    assert!(a.iter().any(|r| r.key == "obj:Номенклатура"));
    // Adding an attribute changes the model signature and rebuilds rows.
    assert!(app.open_editor_for_key("obj:Номенклатура"));
    app.run_editor_add(EditorAddAction::Attribute, 1.0);
    let c = app.designer_rows_cached();
    assert!(!std::rc::Rc::ptr_eq(&a, &c));
}


#[test]
fn support_hints_and_dialog_geometry_are_stable() {
    assert_eq!(support_state_hint(0), "Объект поставщика не редактируется");
    assert_eq!(
        support_state_hint(1),
        "Объект поставщика редактируется с сохранением поддержки"
    );
    assert_eq!(support_state_hint(2), "Объект поставщика снят с поддержки");
    let dlg = support_dialog_rect(0.0, 0.0, 1000.0, 700.0);
    let (ok, cancel, help) = support_button_rects(dlg);
    assert!(dlg.contains(ok.center()));
    assert!(dlg.contains(cancel.center()));
    assert!(dlg.contains(help.center()));
    assert!(ok.right() < cancel.left());
    let row = support_radio_rect(dlg, 1, 1);
    assert!(dlg.contains(row.center()));
    assert!(row.top() > support_radio_rect(dlg, 0, 2).bottom());
    assert!(support_close_rect(dlg).right() <= dlg.right());
}

#[test]
fn common_branch_lists_real_subsystems_and_object_checklist() {
    use remove_1c::meta::{MetadataRef, Subsystem};
    let mut app = designer_app_with_demo();
    let mut cfg = app.session.db.config.clone();
    cfg.subsystem_defs = vec![
        Subsystem {
            guid: "11111111-1111-1111-1111-111111111111".into(),
            name: "Банк".into(),
            synonym: "Банк".into(),
            comment: String::new(),
            parent: None,
            children: vec!["Касса".into()],
            child_guids: Vec::new(),
            content: vec![MetadataRef {
                guid: "22222222-2222-2222-2222-222222222222".into(),
                kind_code: 19,
                name: "ОтчетПоБанку".into(),
                synonym: "Отчет по банку".into(),
            }],
            in_panel: false,
            panel_order: usize::MAX,
        },
        Subsystem {
            guid: "33333333-3333-3333-3333-333333333333".into(),
            name: "Касса".into(),
            synonym: "Касса".into(),
            comment: String::new(),
            parent: Some("Банк".into()),
            children: vec![],
            child_guids: Vec::new(),
            content: vec![],
            in_panel: false,
            panel_order: usize::MAX,
        },
    ];
    app.session.db.config = cfg;
    app.designer_expanded.insert("root".into());
    app.designer_expanded.insert("common".into());
    app.designer_expanded.insert("common:subsystems".into());
    app.designer_expanded
        .insert("subsys:11111111-1111-1111-1111-111111111111".into());
    let rows = app.designer_rows_cached();
    assert!(rows.iter().any(|r| r.key == "common" && r.label == "Общие"));
    assert!(rows.iter().any(|r| r.label == "Подсистемы"));
    assert!(rows.iter().any(|r| r.label == "Общие модули"));
    assert!(rows.iter().any(|r| r.label == "Языки"));
    assert!(rows
        .iter()
        .any(|r| r.key == "subsys:11111111-1111-1111-1111-111111111111" && r.level == 3));
    assert!(rows
        .iter()
        .any(|r| r.key == "subsys:33333333-3333-3333-3333-333333333333" && r.level == 4));

    let checks = collect_sub_check_rows(&app.session.db.config, "ОтчетПоБанку", &HashSet::new());
    assert_eq!(checks.len(), 1);
    assert!(checks[0].checked && checks[0].has_children && !checks[0].expanded);
    let expanded: HashSet<String> =
        HashSet::from(["11111111-1111-1111-1111-111111111111".to_string()]);
    let checks = collect_sub_check_rows(&app.session.db.config, "ОтчетПоБанку", &expanded);
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[1].label, "Касса");
    assert_eq!(checks[1].level, 1);
    assert!(!checks[1].checked);
}


fn test_meta_object(name: &str, syn: &str, kind: ObjectKind) -> MetadataObject {
    MetadataObject {
        name: name.into(),
        synonym: syn.into(),
        kind,
        attributes: Vec::new(),
        tabular_sections: Vec::new(),
        forms: Vec::new(),
        module: String::new(),
        posting: false,
        number_length: 0,
        number_auto: false,
        periodic: false,
    }
}

fn test_meta_ref(code: i64, name: &str, syn: &str) -> remove_1c::meta::MetadataRef {
    remove_1c::meta::MetadataRef {
        guid: format!("g-{}", name),
        kind_code: code,
        name: name.into(),
        synonym: syn.into(),
    }
}

fn test_subsystem(
    guid: &str,
    name: &str,
    syn: &str,
    parent: Option<&str>,
    children: &[&str],
    content: Vec<remove_1c::meta::MetadataRef>,
    in_panel: bool,
    panel_order: usize,
) -> remove_1c::meta::Subsystem {
    remove_1c::meta::Subsystem {
        guid: guid.into(),
        name: name.into(),
        synonym: syn.into(),
        comment: String::new(),
        parent: parent.map(|p| p.to_string()),
        children: children.iter().map(|c| c.to_string()).collect(),
        child_guids: Vec::new(),
        content,
        in_panel,
        panel_order,
    }
}

fn test_enterprise_config() -> Configuration {
    let objects = vec![
        test_meta_object("БанковскиеСчета", "Банковские счета", ObjectKind::Catalog),
        test_meta_object("ПлатежноеПоручение", "Платежное поручение", ObjectKind::Document),
        test_meta_object("КурсыВалют", "Курсы валют", ObjectKind::InformationRegister),
        test_meta_object("ОстаткиТоваров", "Остатки товаров", ObjectKind::AccumulationRegister),
        test_meta_object("ВидыОпераций", "Виды операций", ObjectKind::Enumeration),
    ];
    let defs = vec![
        test_subsystem(
            "s1",
            "БанкИКасса",
            "Банк и касса",
            None,
            &["Касса"],
            vec![
                test_meta_ref(2, "КомандаБанка", "Команда банка"),
                test_meta_ref(56, "БанковскиеСчета", "Банковские счета"),
                test_meta_ref(40, "ПлатежноеПоручение", "Платежное поручение"),
                test_meta_ref(19, "Оборотка", "Оборотно-садовая ведомость"),
                test_meta_ref(20, "ВидыОпераций", "Виды операций"),
            ],
            true,
            1,
        ),
        test_subsystem(
            "s2",
            "Касса",
            "Касса",
            Some("БанкИКасса"),
            &[],
            vec![
                test_meta_ref(33, "КурсыВалют", "Курсы валют"),
                test_meta_ref(17, "Помощник", "Помощник расчета"),
            ],
            false,
            usize::MAX,
        ),
        test_subsystem(
            "s3",
            "ОбменДаннымиСТиС",
            "Обмен данными с ТиС",
            None,
            &[],
            vec![test_meta_ref(2, "КомандаОбмена", "Обмен")],
            true,
            2,
        ),
        test_subsystem(
            "s4",
            "Справочники",
            "Справочники",
            None,
            &[],
            vec![test_meta_ref(56, "БанковскиеСчета", "Банковские счета")],
            true,
            3,
        ),
    ];
    Configuration {
        name: "Тест".into(),
        synonym: "Тест".into(),
        version: "1".into(),
        object_tables: Vec::new(),
        objects,
        subsystems: vec![
            "БанкИКасса".into(),
            "ОбменДаннымиСТиС".into(),
            "Справочники".into(),
        ],
        subsystem_defs: defs,
        metadata_refs: Vec::new(),
        object_extras: Default::default(),
        common_modules: Vec::new(),
        templates: Vec::new(),
    }
}

fn test_ent_item(name: &str, kind: EntItemKind) -> EntItem {
    EntItem {
        name: name.into(),
        title: name.into(),
        kind,
    }
}

#[test]
fn enterprise_shell_sections_resolve_metadata_objects() {
    let cfg = test_enterprise_config();
    let sections = build_ent_sections(&cfg);
    let titles: Vec<&str> = sections.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, vec!["Главное", "Банк и касса", "Справочники"]);
    assert!(sections[0].home);
    assert_eq!(sections[0].id, "home");

    let bank = &sections[1];
    let group_titles: Vec<&str> = bank.groups.iter().map(|g| g.title.as_str()).collect();
    assert_eq!(group_titles, vec!["Банк и касса", "Касса"]);
    let direct: Vec<(&str, EntItemKind)> = bank.groups[0]
        .items
        .iter()
        .map(|i| (i.title.as_str(), i.kind))
        .collect();
    assert_eq!(
        direct,
        vec![
            ("Банковские счета", EntItemKind::Catalog),
            ("Платежное поручение", EntItemKind::Document),
            ("Оборотно-садовая ведомость", EntItemKind::Report),
        ]
    );
    let cash: Vec<(&str, EntItemKind)> = bank.groups[1]
        .items
        .iter()
        .map(|i| (i.title.as_str(), i.kind))
        .collect();
    assert_eq!(
        cash,
        vec![
            ("Курсы валют", EntItemKind::Register),
            ("Помощник расчета", EntItemKind::DataProcessor),
        ]
    );
    // Empty panel section is omitted, legacy Интерфейс77* names are hidden.
    assert!(!sections.iter().any(|s| s.id == "ОбменДаннымиСТиС"));
    // Object de-duplication applies within one section, not across sections.
    assert!(sections[2].groups[0]
        .items
        .iter()
        .any(|i| i.name == "БанковскиеСчета"));

    // Without subsystem metadata the legacy enterprise shell stays active.
    let mut plain = cfg.clone();
    plain.subsystem_defs.clear();
    assert!(build_ent_sections(&plain).is_empty());

    // Without an interface panel resource, top-level subsystems other than
    // Интерфейс77* still produce sections in panel_order.
    let mut no_panel = cfg.clone();
    no_panel.subsystems.clear();
    no_panel.subsystem_defs.push(test_subsystem(
        "s0",
        "Интерфейс77Сервис",
        "Сервис",
        None,
        &[],
        vec![test_meta_ref(56, "БанковскиеСчета", "Банковские счета")],
        true,
        0,
    ));
    let section_ids: Vec<String> = build_ent_sections(&no_panel)
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(section_ids, vec!["home", "БанкИКасса", "Справочники"]);
}

#[test]
fn enterprise_users_read_user_lists_and_fallback() {
    use remove_1c::core::{CatalogItem, Db, InformationRecord, RowMap};
    use std::collections::BTreeMap;
    let mut cfg = test_enterprise_config();
    cfg.objects.clear();
    cfg.subsystem_defs.clear();
    cfg.subsystems.clear();
    let mut db = Db::new(cfg);
    assert_eq!(enterprise_users(&db), vec!["Администратор".to_string()]);
    db.catalogs.insert(
        "Пользователи".into(),
        vec![
            CatalogItem {
                description: "Иванов".into(),
                ..Default::default()
            },
            CatalogItem {
                description: "Петров".into(),
                marked: true,
                ..Default::default()
            },
            CatalogItem {
                description: "  ".into(),
                attrs: RowMap::from([(
                    "Наименование".into(),
                    Value::String("Сидоров".into()),
                )]),
                ..Default::default()
            },
            CatalogItem {
                description: "Иванов".into(),
                ..Default::default()
            },
        ],
    );
    db.catalogs.insert(
        "ГруппыПользователей".into(),
        vec![CatalogItem {
            description: "Админы".into(),
            ..Default::default()
        }],
    );
    db.information_registers.insert(
        "ПользователиИнформационнойБазы".into(),
        vec![InformationRecord {
            recorder: None,
            period: None,
            dims: RowMap::from([(
                "Наименование".into(),
                Value::String("Козлова".into()),
            )]),
            resources: RowMap::new(),
        }],
    );
    assert_eq!(
        enterprise_users(&db),
        vec![
            "Иванов".to_string(),
            "Сидоров".to_string(),
            "Козлова".to_string()
        ]
    );
    db.catalogs.clear();
    db.information_registers.clear();
    db.set_session_context("Текущий", "20260101120000");
    assert_eq!(enterprise_users(&db), vec!["Текущий".to_string()]);
}

#[test]
fn enterprise_login_dialog_fits_window_and_handles_clicks() {
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
    for n in [2usize, 3, 8, 40] {
        let dlg = ent_login_dialog_rect(rect, n);
        assert!(dlg.left() >= rect.left() && dlg.right() <= rect.right());
        assert!(dlg.top() >= rect.top() && dlg.bottom() <= rect.bottom());
        let vis = n.clamp(1, 8);
        let list = ent_login_list_rect(dlg, vis);
        let ok = ent_login_ok_rect(dlg, vis);
        assert!(dlg.contains(list.min) && dlg.contains(list.max));
        assert!(list.bottom() <= ok.top() && ok.bottom() <= dlg.bottom());
        assert!(ok.left() >= dlg.left() && ok.right() <= dlg.right());
        let rows = ent_login_row_rects(dlg, n, 0);
        assert_eq!(rows.len(), vis);
        assert_eq!(rows[0].0, 0);
        for w in rows.windows(2) {
            assert!(w[0].1.bottom() <= w[1].1.top());
        }
        // OK click confirms without selecting another row.
        let (row, confirm) = ent_login_click(rect, n, 0, Some(ok.center()), true, false);
        assert!(row.is_none() && confirm);
        // A single click on a row selects it without confirming.
        let (row, confirm) =
            ent_login_click(rect, n, 0, Some(rows[1].1.center()), true, false);
        assert_eq!(row, Some(rows[1].0));
        assert!(!confirm);
        // A double click on a row selects and confirms it.
        let (row, confirm) =
            ent_login_click(rect, n, 0, Some(rows[1].1.center()), false, true);
        assert_eq!(row, Some(rows[1].0));
        assert!(confirm);
    }
    // A single user still yields a clickable row and a usable dialog.
    let dlg = ent_login_dialog_rect(rect, 1);
    let single = ent_login_row_rects(dlg, 1, 0);
    assert_eq!(single.len(), 1);
    let (row, confirm) =
        ent_login_click(rect, 1, 0, Some(single[0].1.center()), true, false);
    assert_eq!(row, Some(0));
    assert!(!confirm);
    // Long user list scrolls so the selected row stays visible.
    let dlg = ent_login_dialog_rect(rect, 40);
    let rows = ent_login_row_rects(dlg, 40, 39);
    assert!(rows.iter().any(|(i, _)| *i == 39));
    assert!(rows.iter().all(|(_, r)| dlg.contains(r.center())));
    // A tiny window still contains the dialog.
    let small = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(420.0, 300.0));
    let dlg = ent_login_dialog_rect(small, 3);
    assert!(dlg.left() >= small.left() && dlg.right() <= small.right());
    assert!(dlg.top() >= small.top());
}

#[test]
fn enterprise_page_layout_flows_columns_and_bands() {
    let item = |name: &str| EntItem {
        name: name.into(),
        title: name.into(),
        kind: EntItemKind::Catalog,
    };
    assert_eq!(ent_grid_columns(900.0), 3);
    assert_eq!(ent_grid_columns(600.0), 2);
    assert_eq!(ent_grid_columns(400.0), 1);
    let blocks = vec![
        EntPageBlock {
            title: "Банк".into(),
            items: (0..3).map(|i| item(&format!("a{}", i))).collect(),
            more: 0,
        },
        EntPageBlock {
            title: "Касса".into(),
            items: (0..7).map(|i| item(&format!("b{}", i))).collect(),
            more: 2,
        },
    ];
    let lay = layout_ent_blocks(&blocks, 28.0, 900.0, 240.0);
    assert_eq!(lay.headers.len(), 2);
    assert_eq!(lay.items.len(), 10);
    assert_eq!(lay.more.len(), 1);
    let mut all: Vec<egui::Rect> = lay.items.iter().map(|(_, _, r)| *r).collect();
    for (_, p) in &lay.headers {
        all.push(egui::Rect::from_min_size(*p, egui::vec2(10.0, 10.0)));
    }
    for i in 0..all.len() {
        for j in (i + 1)..all.len() {
            assert!(
                !all[i].shrink(0.01).intersects(all[j].shrink(0.01)),
                "{:?} overlaps {:?}",
                all[i],
                all[j]
            );
        }
    }
    let item_cols: HashSet<i32> = lay.items.iter().map(|(_, _, r)| r.left() as i32).collect();
    assert!(
        item_cols.len() >= 2,
        "items flow into the next column: {:?}",
        item_cols
    );
    // Every item keeps its block order inside a column.
    let ca: Vec<_> = lay
        .items
        .iter()
        .filter(|(b, _, _)| *b == 1)
        .map(|(_, ii, r)| (*ii, *r))
        .collect();
    assert_eq!(ca.len(), 7);
    for w in ca.windows(2) {
        if w[0].1.left() == w[1].1.left() {
            assert!(w[0].1.bottom() <= w[1].1.top());
        } else {
            assert!(w[0].1.left() < w[1].1.left());
        }
    }
    // A block taller than every column continues in a new band below.
    let big = vec![EntPageBlock {
        title: "Отчеты".into(),
        items: (0..60).map(|i| item(&format!("r{}", i))).collect(),
        more: 0,
    }];
    let lay = layout_ent_blocks(&big, 0.0, 900.0, 200.0);
    assert!(lay.content_h > 200.0);
    assert_eq!(lay.items.len(), 60);
    let tops: HashSet<i32> = lay.items.iter().map(|(_, _, r)| r.top() as i32).collect();
    assert!(tops.len() > 8, "items flow into several columns/bands");
    // No item ever exceeds the column width.
    let max_right = lay
        .items
        .iter()
        .map(|(_, _, r)| r.right())
        .fold(0.0f32, f32::max);
    assert!(max_right <= 900.0 + 0.01, "max right {}", max_right);
}

#[test]
fn enterprise_shell_login_section_and_item_navigation() {
    let cfg = test_enterprise_config();
    let mut app = App::blank();
    app.mode_designer = false;
    let mut db = remove_1c::core::Db::new(cfg);
    db.catalogs.insert(
        "БанковскиеСчета".into(),
        vec![remove_1c::core::CatalogItem {
            code: "001".into(),
            description: "Основной счет".into(),
            ..Default::default()
        }],
    );
    app.session = Session::with_db(db);
    app.enterprise_commands = Vec::new();
    app.reset_enterprise_shell();

    let shell = app.enterprise_shell.as_ref().expect("data-driven shell");
    assert_eq!(shell.sections.len(), 3);
    assert!(shell.user.is_none(), "login dialog is shown on start");
    assert_eq!(shell.users, vec!["Администратор".to_string()]);

    app.confirm_ent_login(0);
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert_eq!(shell.user.as_deref(), Some("Администратор"));
    assert_eq!(app.session.db.session_user(), "Администратор");

    // Start page blocks: documents, catalogs (object with data first),
    // reports, registers and data processors from the sections.
    let blocks = home_blocks(&app.session.db, &shell.sections);
    let block_titles: Vec<&str> = blocks.iter().map(|b| b.title.as_str()).collect();
    assert_eq!(
        block_titles,
        vec![
            "Документы",
            "Справочники",
            "Отчеты",
            "Регистры",
            "Обработки"
        ]
    );
    assert_eq!(blocks[1].items[0].name, "БанковскиеСчета");
    assert_eq!(blocks[2].items[0].name, "Оборотка");
    assert_eq!(blocks[3].items[0].name, "КурсыВалют");
    assert_eq!(blocks[4].items[0].name, "Помощник");

    // Section switch then a catalog link opens the existing list screen.
    app.ent_activate_section(1);
    assert_eq!(app.enterprise_shell.as_ref().unwrap().active, 1);
    app.ent_open_item(&test_ent_item("БанковскиеСчета", EntItemKind::Catalog));
    assert_eq!(app.session.kind(), "catalogList");
    assert_eq!(
        app.current_list_object().map(|(n, _)| n),
        Some("БанковскиеСчета".to_string())
    );
    // Clicking the section again closes the list and returns to the page.
    app.ent_activate_section(1);
    assert!(app.session.list.is_none());
    assert_eq!(app.enterprise_shell.as_ref().unwrap().active, 1);

    // A register link opens the read-only register list.
    app.ent_open_item(&test_ent_item("КурсыВалют", EntItemKind::Register));
    assert!(app.register_list.is_some());
    assert!(app.session.list.is_none());

    // A report link opens its information page; switching the section
    // (or going back) returns to the section page.
    app.ent_activate_section(1);
    app.ent_open_item(&test_ent_item("Оборотка", EntItemKind::Report));
    let page = app
        .enterprise_shell
        .as_ref()
        .unwrap()
        .page
        .clone()
        .expect("report page");
    assert_eq!(page.kind, EntItemKind::Report);
    assert_eq!(page.section_title, "Банк и касса");
    app.ent_activate_section(0);
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert_eq!(shell.active, 0);
    assert!(shell.page.is_none());
    assert!(app.register_list.is_none());

    // A document link opens the document list.
    app.ent_activate_section(1);
    app.ent_open_item(&test_ent_item("ПлатежноеПоручение", EntItemKind::Document));
    assert_eq!(
        app.current_list_object(),
        Some(("ПлатежноеПоручение".to_string(), ObjectKind::Document))
    );

    // Configurations without subsystem metadata keep the legacy shell.
    let mut legacy = App::blank();
    legacy.session = Session::new();
    legacy.enterprise_shell = Some(EntShell {
        sections: Vec::new(),
        users: Vec::new(),
        user: None,
        login_sel: 0,
        login_error: None,
        active: 0,
        scroll: 0.0,
        page: None,
        search_open: false,
        search_query: String::new(),
        search_sel: 0,
        search_focus: false,
        favorites: Vec::new(),
        history: Vec::new(),
        top_panel: EntTopPanel::None,
        report_form: None,
    });
    legacy.reset_enterprise_shell();
    assert!(legacy.enterprise_shell.is_none());
}

#[test]
fn enterprise_sections_follow_child_guids_when_names_repeat() {
    let objects = vec![
        test_meta_object("ТоварА", "Товар А", ObjectKind::Catalog),
        test_meta_object("ТоварБ", "Товар Б", ObjectKind::Catalog),
    ];
    // Two subsystems named «Отчеты» each have a child named «Детали»; the
    // child with the wrong GUID is listed first to prove traversal uses GUIDs.
    let defs = vec![
        test_subsystem("p1", "Отчеты", "Отчеты", None, &["Детали"], vec![], true, 0),
        test_subsystem("p2", "Отчеты", "Отчеты (служебные)", None, &["Детали"], vec![], true, 1),
        test_subsystem(
            "c2",
            "Детали",
            "Детали служебные",
            Some("Отчеты"),
            &[],
            vec![test_meta_ref(56, "ТоварБ", "Товар Б")],
            false,
            usize::MAX,
        ),
        test_subsystem(
            "c1",
            "Детали",
            "Детали раздела",
            Some("Отчеты"),
            &[],
            vec![test_meta_ref(56, "ТоварА", "Товар А")],
            false,
            usize::MAX,
        ),
    ];
    let mut cfg = Configuration {
        name: "Т".into(),
        synonym: "Т".into(),
        version: "1".into(),
        object_tables: Vec::new(),
        objects,
        subsystems: vec!["Отчеты".into()],
        subsystem_defs: defs,
        metadata_refs: Vec::new(),
        object_extras: Default::default(),
        common_modules: Vec::new(),
        templates: Vec::new(),
    };
    cfg.subsystem_defs[0].child_guids = vec!["c1".into()];
    cfg.subsystem_defs[1].child_guids = vec!["c2".into()];
    let sections = build_ent_sections(&cfg);
    assert_eq!(sections.len(), 2);
    let groups = &sections[1].groups;
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].title, "Детали раздела");
    assert_eq!(groups[0].items[0].name, "ТоварА");
}


fn search_test_shell(cfg: &Configuration) -> EntShell {
    EntShell {
        sections: build_ent_sections(cfg),
        users: vec!["Администратор".into()],
        user: Some("Администратор".into()),
        login_sel: 0,
        login_error: None,
        active: 0,
        scroll: 0.0,
        page: None,
        search_open: true,
        search_query: String::new(),
        search_sel: 0,
        search_focus: false,
        favorites: Vec::new(),
        history: Vec::new(),
        top_panel: EntTopPanel::None,
        report_form: None,
    }
}

#[test]
fn enterprise_search_ranks_sections_and_objects() {
    let cfg = test_enterprise_config();
    let shell = search_test_shell(&cfg);
    assert!(ent_search(&shell, &cfg, "   ", 10).is_empty());

    let hits = ent_search(&shell, &cfg, "банк", 10);
    let titles: Vec<&str> = hits.iter().map(|r| r.title.as_str()).collect();
    assert!(titles.contains(&"Банк и касса"), "{:?}", titles);
    assert!(titles.contains(&"Банковские счета"), "{:?}", titles);
    assert!(matches!(hits[0].hit, EntSearchHit::Section { .. }));

    // Exact title wins and carries the owning section.
    let exact = ent_search(&shell, &cfg, "банковские счета", 10);
    assert_eq!(exact.len(), 1);
    assert!(matches!(
        &exact[0].hit,
        EntSearchHit::Item { item, section: Some(1) } if item.kind == EntItemKind::Catalog
    ));
    assert_eq!(exact[0].kind_label, "Справочник");
    assert_eq!(exact[0].section_title.as_deref(), Some("Банк и касса"));

    // Report / data processor / register / document via synonyms...
    let rep = ent_search(&shell, &cfg, "оборотно", 10);
    assert_eq!(rep.len(), 1);
    assert!(matches!(
        &rep[0].hit,
        EntSearchHit::Item { item, section: Some(1) }
            if item.kind == EntItemKind::Report && item.name == "Оборотка"
    ));
    let proc = ent_search(&shell, &cfg, "помощник", 10);
    assert_eq!(proc.len(), 1);
    assert!(matches!(
        &proc[0].hit,
        EntSearchHit::Item { item, .. } if item.kind == EntItemKind::DataProcessor
    ));
    let reg = ent_search(&shell, &cfg, "курсы", 10);
    assert!(matches!(
        &reg[0].hit,
        EntSearchHit::Item { item, .. } if item.kind == EntItemKind::Register
    ));
    let doc = ent_search(&shell, &cfg, "платежное", 10);
    assert!(matches!(
        &doc[0].hit,
        EntSearchHit::Item { item, .. } if item.kind == EntItemKind::Document
    ));
    // ...and by metadata name (Cyrillic lower-case, no spaces).
    let by_name = ent_search(&shell, &cfg, "курсывалют", 10);
    assert_eq!(by_name.len(), 1);

    // Configuration objects not referenced by any section are searched too.
    let acc = ent_search(&shell, &cfg, "остатки", 10);
    assert_eq!(acc.len(), 1);
    assert!(matches!(
        &acc[0].hit,
        EntSearchHit::Item { item, section: None }
            if item.kind == EntItemKind::Register && item.name == "ОстаткиТоваров"
    ));
    assert_eq!(acc[0].section_title, None);

    assert!(ent_search(&shell, &cfg, "нет такого", 10).is_empty());
    assert_eq!(ent_search(&shell, &cfg, "а", 2).len(), 2);
    assert!(ent_search(&shell, &cfg, "а", 0).is_empty());
}

#[test]
fn enterprise_search_popup_fits_window_under_box() {
    let window = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
    let ts = ent_title_search_rect(0.0, 0.0, 1200.0);
    assert!((ts.right() - (1200.0 - 237.0)).abs() < 0.01);
    for n in [0usize, 1, 5, 10] {
        let popup = ent_search_popup_rect(window, ts, n);
        assert!(popup.top() > ts.bottom());
        assert!(popup.left() >= window.left() && popup.right() <= window.right());
        assert!(popup.bottom() <= window.bottom());
        assert!((popup.right() - ts.right()).abs() < 0.01);
        let rows = ent_search_row_rects(popup, n);
        assert_eq!(rows.len(), n);
        for r in &rows {
            assert!(popup.contains(r.center()));
        }
        if n > 0 {
            assert!(rows[0].top() >= popup.top() + 24.0);
            for w in rows.windows(2) {
                assert!(w[0].bottom() <= w[1].top());
            }
        }
    }
    // Popup stays right-aligned under the search box and inside a narrow window.
    let small = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(900.0, 600.0));
    let ts_small = ent_title_search_rect(0.0, 0.0, 900.0);
    let popup = ent_search_popup_rect(small, ts_small, 10);
    assert!(popup.left() >= small.left() && popup.right() <= small.right());
    assert!(popup.bottom() <= small.bottom());
    for w in [900.0f32, 1200.0, 1600.0] {
        let ts = ent_title_search_rect(0.0, 0.0, w);
        let clear = ent_search_clear_rect(ts);
        assert!(ts.contains(clear.center()));
    }
}

#[test]
fn enterprise_search_opens_selected_object_or_section() {
    let cfg = test_enterprise_config();
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::with_db(remove_1c::core::Db::new(cfg));
    app.reset_enterprise_shell();
    app.confirm_ent_login(0);

    // Empty query: no results, Enter keeps the search open.
    app.ent_open_search();
    assert!(app.enterprise_shell.as_ref().unwrap().search_open);
    assert!(app.enterprise_shell.as_ref().unwrap().search_focus);
    assert!(app.ent_search_results().is_empty());
    assert!(!app.ent_submit_search());
    assert!(app.enterprise_shell.as_ref().unwrap().search_open);

    // Catalog result opens the list screen in its section.
    {
        let shell = app.enterprise_shell.as_mut().unwrap();
        shell.search_query = "банковские счета".into();
        shell.search_sel = 0;
    }
    let results = app.ent_search_results();
    assert_eq!(results.len(), 1);
    assert!(app.ent_submit_search());
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert!(!shell.search_open);
    assert!(shell.search_query.is_empty());
    assert_eq!(shell.active, 1);
    assert!(app.session.list.is_some());
    assert_eq!(
        app.current_list_object().map(|(n, _)| n),
        Some("БанковскиеСчета".to_string())
    );

    // Report result closes the list and opens the report page in its section.
    app.ent_open_search();
    app.enterprise_shell.as_mut().unwrap().search_query = "оборотно".into();
    assert!(app.ent_submit_search());
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert_eq!(shell.active, 1);
    assert!(app.session.list.is_none());
    assert_eq!(
        shell.page.as_ref().map(|p| p.name.as_str()),
        Some("Оборотка")
    );

    // Section result switches the section and closes the object page.
    app.ent_open_search();
    app.enterprise_shell.as_mut().unwrap().search_query = "справочники".into();
    let res = app.ent_search_results();
    assert!(matches!(res[0].hit, EntSearchHit::Section { index: 2 }));
    assert!(app.ent_submit_search());
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert_eq!(shell.active, 2);
    assert!(shell.page.is_none());
    assert!(app.session.list.is_none());

    // A register not referenced by a section still opens its register list.
    app.ent_open_search();
    app.enterprise_shell.as_mut().unwrap().search_query = "остатки".into();
    assert!(app.ent_submit_search());
    assert!(app.register_list.is_some());
    assert_eq!(app.enterprise_shell.as_ref().unwrap().active, 2);

    // Escape closes the search (close_ent_search is the Esc path).
    app.ent_open_search();
    assert!(app.enterprise_shell.as_ref().unwrap().search_open);
    app.close_ent_search();
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert!(!shell.search_open);
    assert!(shell.search_query.is_empty());
    assert!(!shell.search_focus);
}


#[test]
fn enterprise_search_shortcut_accepts_ctrl_shift_f_on_any_layout() {
    let mk = |key, physical_key, ctrl, shift| egui::Event::Key {
        key,
        physical_key,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers {
            ctrl,
            shift,
            command: ctrl,
            ..Default::default()
        },
    };
    assert!(ent_search_shortcut(&mk(
        egui::Key::F,
        Some(egui::Key::F),
        true,
        true
    )));
    // Russian layout: the logical key is Cyrillic «А», the physical key is F.
    assert!(ent_search_shortcut(&mk(
        egui::Key::A,
        Some(egui::Key::F),
        true,
        true
    )));
    assert!(!ent_search_shortcut(&mk(
        egui::Key::F,
        Some(egui::Key::F),
        true,
        false
    )));
    assert!(!ent_search_shortcut(&mk(
        egui::Key::F,
        Some(egui::Key::F),
        false,
        true
    )));
    assert!(!ent_search_shortcut(&mk(
        egui::Key::A,
        Some(egui::Key::F),
        false,
        true
    )));
    let mut up = mk(egui::Key::F, Some(egui::Key::F), true, true);
    if let egui::Event::Key { pressed, .. } = &mut up {
        *pressed = false;
    }
    assert!(!ent_search_shortcut(&up));
}

fn run_pass_clear(ctx: &egui::Context, input: egui::RawInput, f: impl FnMut(&egui::Context)) {
    let mut out = ctx.run_pass(input, f);
    out.textures_delta.clear();
}

#[test]
fn enterprise_search_keys_open_navigate_and_submit() {
    let cfg = test_enterprise_config();
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::with_db(remove_1c::core::Db::new(cfg));
    app.reset_enterprise_shell();
    app.confirm_ent_login(0);
    let ctx = egui::Context::default();
    let key_ev = |key: egui::Key, modifiers: egui::Modifiers| egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    };
    // Ctrl+Shift+F opens the search and is consumed from the event list.
    let mut handled = false;
    let mut left_f = false;
    let mut opened_after = false;
    run_pass_clear(&ctx, 
        egui::RawInput {
            events: vec![key_ev(
                egui::Key::F,
                egui::Modifiers {
                    ctrl: true,
                    command: true,
                    shift: true,
                    ..Default::default()
                },
            )],
            ..Default::default()
        },
        |ctx| {
            handled = app.handle_ent_search_keys(ctx);
            left_f = ctx.input(|i| {
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Key { key: egui::Key::F, .. }))
            });
            opened_after = app.enterprise_shell.as_ref().unwrap().search_open;
        },
    );
    assert!(handled && !left_f && opened_after);

    // The real TextEdit writes into shell.search_query; simulate a query.
    app.enterprise_shell.as_mut().unwrap().search_query = "банк".into();
    let hits = app.ent_search_results();
    assert_eq!(hits.len(), 2);

    // Down arrow moves the highlight and is consumed from the event list.
    run_pass_clear(&ctx, 
        egui::RawInput {
            events: vec![key_ev(egui::Key::ArrowDown, egui::Modifiers::NONE)],
            ..Default::default()
        },
        |ctx| {
            assert!(app.handle_ent_search_keys(ctx));
            assert!(!ctx.input(|i| {
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Key { key: egui::Key::ArrowDown, .. }))
            }));
        },
    );
    assert_eq!(app.enterprise_shell.as_ref().unwrap().search_sel, 1);
    let hits = app.ent_search_results();
    assert_eq!(hits[1].title, "Банковские счета");

    // Enter opens the highlighted catalog in the «Банк и касса» section.
    run_pass_clear(&ctx, 
        egui::RawInput {
            events: vec![key_ev(egui::Key::Enter, egui::Modifiers::NONE)],
            ..Default::default()
        },
        |ctx| {
            assert!(app.handle_ent_search_keys(ctx));
        },
    );
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert!(!shell.search_open);
    assert_eq!(shell.active, 1);
    assert!(app.session.list.is_some());
    assert_eq!(
        app.current_list_object().map(|(n, _)| n),
        Some("БанковскиеСчета".to_string())
    );

    // Esc closes a reopened search and clears the query.
    app.ent_open_search();
    app.enterprise_shell.as_mut().unwrap().search_query = "банк".into();
    run_pass_clear(&ctx, 
        egui::RawInput {
            events: vec![key_ev(egui::Key::Escape, egui::Modifiers::NONE)],
            ..Default::default()
        },
        |ctx| {
            assert!(app.handle_ent_search_keys(ctx));
        },
    );
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert!(!shell.search_open);
    assert!(shell.search_query.is_empty());
}


#[test]
fn enterprise_list_titles_use_object_synonyms_in_new_shell() {
    let cfg = test_enterprise_config();
    let mut app = App::blank();
    app.session = Session::with_db(remove_1c::core::Db::new(cfg));
    // Legacy shell keeps generic/registered titles unchanged.
    assert_eq!(app.list_display_title("ФормаСписка"), "ФормаСписка");
    app.mode_designer = false;
    app.reset_enterprise_shell();
    app.confirm_ent_login(0);
    app.ent_activate_section(1);
    app.ent_open_item(&test_ent_item("БанковскиеСчета", EntItemKind::Catalog));
    assert_eq!(app.list_display_title("ФормаСписка"), "Банковские счета");
    assert_eq!(app.list_display_title("БанковскиеСчета"), "Банковские счета");
    app.ent_activate_section(1);
    app.ent_open_item(&test_ent_item("ПлатежноеПоручение", EntItemKind::Document));
    assert_eq!(app.list_display_title("ФормаСписка"), "Платежное поручение");
    app.ent_activate_section(1);
    app.ent_open_item(&test_ent_item("КурсыВалют", EntItemKind::Register));
    assert_eq!(app.list_display_title("ФормаСписка"), "Курсы валют");
    // During the shell frame the shell state is taken out for painting; the
    // drawing flag keeps synonym titles working for the embedded screens.
    let saved = app.enterprise_shell.take();
    app.enterprise_shell_drawing = true;
    assert_eq!(app.list_display_title("ФормаСписка"), "Курсы валют");
    app.enterprise_shell_drawing = false;
    app.enterprise_shell = saved;
    assert_eq!(app.object_display_title("НетТакого"), "НетТакого");
}


#[test]
fn enterprise_favorites_and_history_helpers_dedupe_and_cap() {
    let a = EntPlace::Section {
        id: "БанкИКасса".into(),
        title: "Банк и касса".into(),
    };
    let b = EntPlace::Item {
        item: test_ent_item("БанковскиеСчета", EntItemKind::Catalog),
        section_id: Some("Справочники".into()),
        section_title: Some("Справочники".into()),
    };
    let mut fav: Vec<EntPlace> = Vec::new();
    assert!(toggle_favorite(&mut fav, a.clone()));
    assert_eq!(fav.len(), 1);
    assert!(toggle_favorite(&mut fav, b.clone()));
    assert_eq!(fav, vec![a.clone(), b.clone()]);
    assert!(!toggle_favorite(&mut fav, a.clone()));
    assert_eq!(fav, vec![b.clone()]);

    let mut hist: Vec<EntPlace> = Vec::new();
    push_history(&mut hist, a.clone());
    push_history(&mut hist, b.clone());
    push_history(&mut hist, a.clone());
    assert_eq!(hist, vec![a.clone(), b.clone()]);
    for i in 0..HISTORY_LIMIT + 5 {
        push_history(
            &mut hist,
            EntPlace::Section {
                id: format!("s{}", i),
                title: format!("Раздел {}", i),
            },
        );
    }
    assert_eq!(hist.len(), HISTORY_LIMIT);
    assert_eq!(hist[0].title(), "Раздел 34");
    assert!(!hist.iter().any(|p| p == &b));
    assert_eq!(a.subtitle(), "Раздел");
    assert_eq!(b.subtitle(), "Справочник · Справочники");
    assert_eq!(b.title(), "БанковскиеСчета");
}

#[test]
fn enterprise_places_state_roundtrips_users_kinds_and_escapes() {
    use std::collections::BTreeMap;
    let section = EntPlace::Section {
        id: "БанкИКасса".into(),
        title: "Банк и касса".into(),
    };
    let escaped = EntPlace::Section {
        id: "ID\tс\nпереносом\\".into(),
        title: "Текст с \t табом, \n переносом и \\ слэшем".into(),
    };
    let mut favorites = vec![section.clone(), escaped.clone()];
    for (i, kind) in [
        EntItemKind::Catalog,
        EntItemKind::Document,
        EntItemKind::Register,
        EntItemKind::Report,
        EntItemKind::DataProcessor,
    ]
    .into_iter()
    .enumerate()
    {
        favorites.push(EntPlace::Item {
            item: EntItem {
                name: format!("Объект{}", i),
                title: format!("Объект №{}", i),
                kind,
            },
            section_id: if i % 2 == 0 {
                Some("Раздел\t1".into())
            } else {
                None
            },
            section_title: if i % 2 == 0 {
                Some(format!("Раздел\n{}", i))
            } else {
                Some(String::new())
            },
        });
    }
    let full = EntPlace::Item {
        item: EntItem {
            name: "БанковскиеСчета".into(),
            title: "Банковские счета".into(),
            kind: EntItemKind::Catalog,
        },
        section_id: Some("Справочники".into()),
        section_title: Some("Справочники".into()),
    };
    let mut map: BTreeMap<String, EntUserPlaces> = BTreeMap::new();
    map.insert(
        "Администратор".into(),
        EntUserPlaces {
            favorites: favorites.clone(),
            history: vec![full.clone(), section.clone(), escaped.clone()],
        },
    );
    map.insert(
        "Пользователь\tс\nименем\\".into(),
        EntUserPlaces {
            favorites: vec![full.clone()],
            history: Vec::new(),
        },
    );
    let text = encode_enterprise_state(&map);
    assert!(text.starts_with(&format!("{}\n", ENT_STATE_HEADER)));
    // Escapes keep each place on one physical line even with tabs/newlines.
    assert_eq!(
        text.lines().count(),
        1 + favorites.len() + 3 + 1,
        "one header line plus one line per place"
    );
    assert_eq!(parse_enterprise_state(&text), map);
    // A UTF-8 BOM from an external editor is tolerated.
    assert_eq!(
        parse_enterprise_state(&format!("\u{feff}{}", text)),
        map
    );
    // A missing/foreign header discards the file instead of misreading it.
    assert!(parse_enterprise_state("").is_empty());
    assert!(parse_enterprise_state("foreign header\nА\tF\tS\ts\tт\n").is_empty());
}

#[test]
fn enterprise_state_parser_skips_damaged_lines_and_dedupes() {
    let mut text = String::new();
    text.push_str(ENT_STATE_HEADER);
    text.push('\n');
    // Damaged lines: empty user, invalid escapes/options, wrong field count,
    // unknown list kind, unknown item kind and an unknown place kind.
    text.push_str("\tF\tS\tempty-user\t...\n");
    text.push_str("А\tX\tS\tsec\tРаздел\n");
    text.push_str("А\tF\tS\tbad\\q\t...\n");
    text.push_str("А\tF\tS\ttoo-few\n");
    text.push_str("А\tH\tI\tobj\tОбъект\tunknown-kind\t0\t0\n");
    text.push_str("А\tH\tI\tobj\tОбъект\tcatalog\t2bad\t0\n");
    text.push_str("А\tH\tZ\tsec\tРаздел\n");
    // Valid lines: duplicates collapse, order is preserved.
    text.push_str("А\tF\tS\tsec\tРаздел\n");
    text.push_str("А\tF\tS\tsec\tРаздел\n");
    text.push_str("А\tH\tI\tobj\tОбъект\tcatalog\t0\t0\n");
    text.push_str("А\tH\tS\tsec\tРаздел\n");
    text.push_str("А\tH\tS\tsec\tРаздел\n");
    // History is capped at HISTORY_LIMIT: the first saved entries win, since
    // the file stores history most-recent-first.
    for i in 0..HISTORY_LIMIT + 5 {
        text.push_str(&format!("Б\tH\tS\ts{}\tРаздел {}\n", i, i));
    }
    let map = parse_enterprise_state(&text);
    assert_eq!(map.len(), 2);
    let a = &map["А"];
    assert_eq!(
        a.favorites,
        vec![EntPlace::Section {
            id: "sec".into(),
            title: "Раздел".into(),
        }]
    );
    assert_eq!(
        a.history,
        vec![
            EntPlace::Item {
                item: EntItem {
                    name: "obj".into(),
                    title: "Объект".into(),
                    kind: EntItemKind::Catalog,
                },
                section_id: None,
                section_title: None,
            },
            EntPlace::Section {
                id: "sec".into(),
                title: "Раздел".into(),
            },
        ]
    );
    let b = &map["Б"];
    assert_eq!(b.favorites.len(), 0);
    assert_eq!(b.history.len(), HISTORY_LIMIT);
    assert_eq!(b.history[0].title(), "Раздел 0");
    assert_eq!(b.history[HISTORY_LIMIT - 1].title(), "Раздел 29");
    assert!(!b.history.iter().any(|p| p.title() == "Раздел 30"));
}

#[test]
fn enterprise_favorites_and_history_persist_between_runs() {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dir = std::env::temp_dir().join(format!(
        "remove1c-ent-state-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let state_file = dir.join("enterprise_state.txt");
    let new_app = |path: &std::path::Path| {
        let mut app = App::blank();
        app.mode_designer = false;
        app.session = Session::with_db(remove_1c::core::Db::new(test_enterprise_config()));
        app.enterprise_state_path = Some(path.to_path_buf());
        app.reset_enterprise_shell();
        app
    };

    // Run 1: first login has nothing saved; section visits and opened objects
    // are written to history immediately, favorites on each toggle.
    let mut first = new_app(&state_file);
    first.confirm_ent_login(0);
    {
        let shell = first.enterprise_shell.as_ref().unwrap();
        assert_eq!(shell.user.as_deref(), Some("Администратор"));
        assert!(shell.favorites.is_empty() && shell.history.is_empty());
    }
    assert!(
        !state_file.exists(),
        "nothing is written before the first change"
    );
    first.ent_activate_section(1);
    assert!(
        state_file.exists(),
        "visiting a section persists history immediately"
    );
    let item = first.enterprise_shell.as_ref().unwrap().sections[1].groups[0].items[0].clone();
    assert_eq!(item.name, "БанковскиеСчета");
    first.ent_open_item(&item);
    let section_place = EntPlace::Section {
        id: "БанкИКасса".into(),
        title: "Банк и касса".into(),
    };
    let item_place = first.enterprise_shell.as_ref().unwrap().history[0].clone();
    assert!(matches!(item_place, EntPlace::Item { .. }));
    assert!(first.ent_toggle_favorite(section_place.clone()));
    assert!(first.ent_toggle_favorite(item_place.clone()));
    first.ent_remove_favorite(0);
    assert_eq!(
        first.enterprise_shell.as_ref().unwrap().favorites,
        vec![item_place.clone()]
    );
    first.ent_remove_favorite(99);
    assert_eq!(
        first.enterprise_shell.as_ref().unwrap().favorites,
        vec![item_place.clone()],
        "out-of-range removal is a no-op"
    );
    assert!(first.ent_toggle_favorite(section_place.clone()));
    let expected_favorites = first.enterprise_shell.as_ref().unwrap().favorites.clone();
    let expected_history = first.enterprise_shell.as_ref().unwrap().history.clone();
    assert_eq!(
        expected_favorites,
        vec![item_place.clone(), section_place.clone()]
    );
    assert_eq!(
        expected_history,
        vec![item_place.clone(), section_place.clone()]
    );

    // Run 2: a fresh App for the same base/user restores both lists in order.
    let mut second = new_app(&state_file);
    second.confirm_ent_login(0);
    {
        let shell = second.enterprise_shell.as_ref().unwrap();
        assert_eq!(shell.user.as_deref(), Some("Администратор"));
        assert_eq!(shell.favorites, expected_favorites);
        assert_eq!(shell.history, expected_history);
        assert_eq!(second.session.db.session_user(), "Администратор");
    }

    // A second user starts empty; their places are stored in the same file
    // without disturbing the first user's records.
    second
        .enterprise_shell
        .as_mut()
        .unwrap()
        .users
        .push("Другой".into());
    second.confirm_ent_login(1);
    {
        let shell = second.enterprise_shell.as_ref().unwrap();
        assert_eq!(shell.user.as_deref(), Some("Другой"));
        assert!(shell.favorites.is_empty() && shell.history.is_empty());
    }
    assert!(second.ent_toggle_favorite(section_place.clone()));
    second.ent_activate_section(1);
    let other_history = vec![section_place.clone()];

    // Run 3: both users keep their own data; clearing user 1's lists persists.
    let mut third = new_app(&state_file);
    third.confirm_ent_login(0);
    assert_eq!(
        third.enterprise_shell.as_ref().unwrap().favorites,
        expected_favorites
    );
    assert_eq!(
        third.enterprise_shell.as_ref().unwrap().history,
        expected_history
    );
    third.ent_clear_favorites();
    assert!(third.enterprise_shell.as_ref().unwrap().favorites.is_empty());
    third.ent_clear_history();
    assert!(third.enterprise_shell.as_ref().unwrap().history.is_empty());

    // Run 4: user 1 still starts empty; user 2's places survived both clears.
    let mut fourth = new_app(&state_file);
    fourth.confirm_ent_login(0);
    {
        let shell = fourth.enterprise_shell.as_ref().unwrap();
        assert!(shell.favorites.is_empty(), "cleared favorites stay cleared");
        assert!(shell.history.is_empty(), "cleared history stays cleared");
    }
    fourth
        .enterprise_shell
        .as_mut()
        .unwrap()
        .users
        .push("Другой".into());
    fourth.confirm_ent_login(1);
    {
        let shell = fourth.enterprise_shell.as_ref().unwrap();
        assert_eq!(shell.user.as_deref(), Some("Другой"));
        assert_eq!(shell.favorites, vec![section_place.clone()]);
        assert_eq!(shell.history, other_history);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn enterprise_top_panel_geometry_fits_and_rows_are_ordered() {
    let window = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
    let icons = ent_title_icon_rects(0.0, 0.0, 1200.0);
    for r in icons.iter() {
        assert!(r.top() >= 0.0 && r.bottom() <= 30.0);
        assert!(r.right() < 1200.0 - 84.0);
    }
    for kind in [EntTopPanel::Favorites, EntTopPanel::History] {
        for rows in [0usize, 1, 5, 10] {
            let p = ent_top_panel_rect(window, kind, rows);
            assert!(p.top() > 30.0 && p.bottom() <= window.bottom());
            assert!(p.right() <= window.right() && p.left() >= window.left());
            let rr = ent_top_panel_row_rects(p, kind, rows);
            assert_eq!(rr.len(), rows.min(10));
            for r in &rr {
                assert!(p.contains(r.center()));
            }
            for w in rr.windows(2) {
                assert!(w[0].bottom() <= w[1].top());
            }
            let footer = ent_top_panel_footer_rect(p);
            assert!(p.contains(footer.center()));
            if let Some(last) = rr.last() {
                assert!(last.bottom() <= footer.top());
            }
            if let Some(first) = rr.first() {
                let remove = ent_top_panel_remove_rect(*first);
                assert!(first.contains(remove.center()));
                assert!(remove.right() <= first.right());
            }
        }
    }
    let menu = ent_top_panel_rect(window, EntTopPanel::Menu, 4);
    let rows = ent_top_panel_row_rects(menu, EntTopPanel::Menu, 4);
    assert_eq!(rows.len(), 4);
    for r in &rows {
        assert!(menu.contains(r.center()));
    }
    for w in rows.windows(2) {
        assert!(w[0].bottom() <= w[1].top());
    }
    let about = ent_top_panel_rect(window, EntTopPanel::About, 0);
    assert!(about.top() > 30.0 && about.bottom() <= window.bottom());
    assert_eq!(
        ent_top_panel_rect(window, EntTopPanel::None, 0),
        egui::Rect::NOTHING
    );
}

#[test]
fn enterprise_history_and_favorites_navigate_from_popovers() {
    let cfg = test_enterprise_config();
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::with_db(remove_1c::core::Db::new(cfg));
    app.reset_enterprise_shell();
    app.confirm_ent_login(0);
    assert!(app.enterprise_shell.as_ref().unwrap().history.is_empty());

    // Activating a section records it in history («Главное» is not recorded).
    app.ent_activate_section(1);
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert_eq!(shell.history.len(), 1);
    assert_eq!(shell.history[0].title(), "Банк и касса");
    assert!(matches!(shell.history[0], EntPlace::Section { .. }));

    // Opening a catalog records the object with its owning section.
    app.ent_open_item(&test_ent_item("БанковскиеСчета", EntItemKind::Catalog));
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert_eq!(shell.history.len(), 2);
    match &shell.history[0] {
        EntPlace::Item {
            item,
            section_id,
            section_title,
        } => {
            assert_eq!(item.name, "БанковскиеСчета");
            assert_eq!(section_id.as_deref(), Some("БанкИКасса"));
            assert_eq!(section_title.as_deref(), Some("Банк и касса"));
        }
        other => panic!("expected item history entry, got {:?}", other),
    }
    assert_eq!(shell.history[1].title(), "Банк и касса");
    let item_place = app.enterprise_shell.as_ref().unwrap().history[0].clone();

    // Navigating from history switches section, opens the list and moves the
    // entry to the front without duplicating it.
    app.ent_activate_section(2);
    assert_eq!(app.enterprise_shell.as_ref().unwrap().active, 2);
    app.ent_apply_place(&item_place);
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert_eq!(shell.active, 1);
    assert!(app.session.list.is_some());
    assert_eq!(shell.history[0], item_place);
    assert_eq!(shell.history.iter().filter(|p| **p == item_place).count(), 1);

    // A section place returns to the section page and closes the list.
    let sec_place = EntPlace::Section {
        id: "Справочники".into(),
        title: "Справочники".into(),
    };
    app.ent_apply_place(&sec_place);
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert_eq!(shell.active, 2);
    assert!(app.session.list.is_none());
    assert!(shell.page.is_none());
    assert_eq!(shell.history[0], sec_place);

    // Favorites: toggle a section and an item, navigate to the item from a
    // different section, remove one.
    let fav_sec = EntPlace::Section {
        id: "БанкИКасса".into(),
        title: "Банк и касса".into(),
    };
    {
        let favs = &mut app.enterprise_shell.as_mut().unwrap().favorites;
        assert!(toggle_favorite(favs, fav_sec.clone()));
        assert!(toggle_favorite(favs, item_place.clone()));
    }
    app.ent_activate_section(0);
    app.ent_apply_place(&item_place);
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert_eq!(shell.active, 1);
    assert!(app.session.list.is_some());
    // Unknown section id is ignored without closing the open screen.
    app.ent_apply_place(&EntPlace::Section {
        id: "Нет".into(),
        title: "Нет".into(),
    });
    assert_eq!(app.enterprise_shell.as_ref().unwrap().active, 1);
    {
        let favs = &mut app.enterprise_shell.as_mut().unwrap().favorites;
        assert!(!toggle_favorite(favs, fav_sec));
        assert_eq!(favs.len(), 1);
    }

    // Esc closes an open popover (handled by the search/popover key handler).
    app.enterprise_shell.as_mut().unwrap().top_panel = EntTopPanel::Favorites;
    let ctx = egui::Context::default();
    let esc = egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: Some(egui::Key::Escape),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    let mut handled = false;
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![esc],
            ..Default::default()
        },
        |ctx| {
            handled = app.handle_ent_search_keys(ctx);
        },
    );
    assert!(handled);
    assert_eq!(
        app.enterprise_shell.as_ref().unwrap().top_panel,
        EntTopPanel::None
    );
}


#[test]
fn common_branch_lists_metadata_refs_for_modules_roles_options() {
    use remove_1c::meta::MetadataRef;
    let mut app = designer_app_with_demo();
    app.session.db.config.metadata_refs = vec![
        MetadataRef {
            guid: "m1".into(),
            kind_code: 12,
            name: "ОбщегоНазначения".into(),
            synonym: "Общего назначения".into(),
        },
        MetadataRef {
            guid: "m2".into(),
            kind_code: 12,
            name: "БухгалтерскийУчет".into(),
            synonym: "Бухгалтерский учет".into(),
        },
        // Duplicate descriptor name under another GUID is shown once.
        MetadataRef {
            guid: "m3".into(),
            kind_code: 12,
            name: "ОбщегоНазначения".into(),
            synonym: "Общего назначения".into(),
        },
        MetadataRef {
            guid: "r1".into(),
            kind_code: 6,
            name: "ПолныеПрава".into(),
            synonym: "Полные права".into(),
        },
        // Class 2 is a functional option; constants (16), templates (102)
        // and reports (19) share other classes and must not leak in here.
        MetadataRef {
            guid: "f1".into(),
            kind_code: 2,
            name: "ИспользоватьШифрование".into(),
            synonym: "Использовать шифрование".into(),
        },
        MetadataRef {
            guid: "c1".into(),
            kind_code: 16,
            name: "КонстантаТест".into(),
            synonym: "Константа тест".into(),
        },
        MetadataRef {
            guid: "t1".into(),
            kind_code: 102,
            name: "ПФ_MXL_Тест".into(),
            synonym: "Печатная форма тест".into(),
        },
        MetadataRef {
            guid: "x1".into(),
            kind_code: 19,
            name: "КассоваяКнига".into(),
            synonym: "Кассовая книга".into(),
        },
    ];
    for key in [
        "root",
        "common",
        "common:common_modules",
        "common:roles",
        "common:functional_options",
        "common:common_forms",
    ] {
        app.designer_expanded.insert(key.into());
    }
    let rows = app.designer_rows_cached();
    let has = |key: &str, label: &str| {
        rows.iter()
            .any(|r| r.key == key && r.label == label && r.level == 3)
    };
    assert!(has("common:common_modules:m1", "ОбщегоНазначения"));
    assert!(has("common:common_modules:m2", "БухгалтерскийУчет"));
    assert!(has("common:roles:r1", "ПолныеПрава"));
    assert!(has("common:functional_options:f1", "ИспользоватьШифрование"));
    assert_eq!(
        rows.iter()
            .filter(|r| r.label == "ОбщегоНазначения")
            .count(),
        1,
        "duplicate metadata descriptors are deduplicated"
    );
    assert!(!rows.iter().any(|r| r.label == "КассоваяКнига"));
    assert!(!rows.iter().any(|r| r.label == "КонстантаТест"));
    assert!(!rows.iter().any(|r| r.label == "ПФ_MXL_Тест"));
    assert!(!rows.iter().any(|r| r.key.starts_with("common:functional_options:c1")));
    // Expanded category without matching metadata stays empty.
    assert!(!rows.iter().any(|r| r.key.starts_with("common:common_forms:")));

    // Tree search filters the category rows by name or synonym.
    app.designer_search = "бухг".into();
    let rows = app.designer_rows_cached();
    assert!(rows.iter().any(|r| r.label == "БухгалтерскийУчет"));
    assert!(!rows.iter().any(|r| r.label == "ОбщегоНазначения"));
    assert!(!rows.iter().any(|r| r.label == "ПолныеПрава"));

    // Category headers advertise expandability (little + under the icon).
    app.designer_search.clear();
    let rows = app.designer_rows_cached();
    for key in [
        "common:common_modules",
        "common:roles",
        "common:functional_options",
    ] {
        let row = rows.iter().find(|r| r.key == key).expect("category row");
        assert!(row.expandable, "{} should be expandable", key);
    }
}

#[test]
fn object_editor_tabs_show_config_extras_for_commands_templates_and_options() {
    use remove_1c::meta::{MetaCommand, MetaTemplate, MetadataRef, ObjectExtras};
    let mut app = designer_app_with_demo();
    app.session.db.config.object_extras.insert(
        "Номенклатура".into(),
        ObjectExtras {
            commands: vec![MetaCommand {
                name: "КомандаОткрытияФормыСчетов".into(),
                synonym: "Правила определения счетов учета".into(),
            }],
            templates: vec![MetaTemplate {
                guid: String::new(),
                name: "ПФ_MXL_Номенклатура".into(),
                synonym: "Номенклатура".into(),
            }],
            functional_options: vec![MetadataRef {
                guid: "opt-1".into(),
                kind_code: 2,
                name: "ИнтерфейсИнтеграцииСБанком".into(),
                synonym: "Интерфейс интеграции с банком".into(),
            }],
            ..Default::default()
        },
    );
    {
        let project = app.project.as_ref().unwrap();
        let cfg = &app.session.db.config;
        for (tab, title, expected) in [
            (
                ObjTabId::FunctionalOptions,
                "Функциональные опции",
                (
                    "opt-1",
                    "ИнтерфейсИнтеграцииСБанком",
                    "Интерфейс интеграции с банком",
                ),
            ),
            (
                ObjTabId::Commands,
                "Команды",
                (
                    "КомандаОткрытияФормыСчетов",
                    "КомандаОткрытияФормыСчетов",
                    "Правила определения счетов учета",
                ),
            ),
            (
                ObjTabId::Templates,
                "Макеты",
                (
                    "ПФ_MXL_Номенклатура",
                    "ПФ_MXL_Номенклатура",
                    "Номенклатура",
                ),
            ),
        ] {
            let content = obj_editor::tab_content_with_config(project, cfg, "Номенклатура", tab);
            let sec = content
                .sections
                .iter()
                .find(|s| s.title == title)
                .unwrap_or_else(|| panic!("missing section {}", title));
            let row = sec
                .rows
                .iter()
                .find(|r| r.id == expected.0)
                .unwrap_or_else(|| panic!("missing row {} in {}", expected.0, title));
            assert_eq!(row.cells, vec![expected.1, expected.2]);
            assert!(!row.editable, "decoded extras are read-only");
            assert!(content.actions.is_empty(), "no mutation buttons for extras");
        }
    }
    // Opening the editor on such a tab selects the real page and keeps data.
    assert!(app.open_object_editor("Номенклатура", Some(ObjTabId::Commands)));
    let tabs = obj_editor::tabs_for(app.project.as_ref().unwrap(), "Номенклатура");
    let commands_page = tabs.iter().position(|t| t.id == ObjTabId::Commands).unwrap();
    assert_eq!(app.editor_page, commands_page);
    let content = obj_editor::tab_content_with_config(
        app.project.as_ref().unwrap(),
        &app.session.db.config,
        &app.editor_object,
        tabs[app.editor_page].id,
    );
    assert!(content
        .sections
        .iter()
        .any(|s| s.title == "Команды" && !s.rows.is_empty()));
    // Objects without decoded extras stay empty (the UI shows no fake rows).
    assert!(obj_editor::tab_content_with_config(
        app.project.as_ref().unwrap(),
        &app.session.db.config,
        "Заказы",
        ObjTabId::Templates,
    )
    .sections
    .is_empty());
}

#[test]
fn object_editor_tabs_show_links_hierarchy_input_fields_and_movements() {
    use remove_1c::meta::{InputFieldDef, MetadataRef, ObjectExtras, RoleRights};
    let mut app = designer_app_with_demo();
    let link = |guid: &str, name: &str, kind_code: i64| MetadataRef {
        guid: guid.into(),
        kind_code,
        name: name.into(),
        synonym: format!("{} (синоним)", name),
    };
    app.session.db.config.object_extras.insert(
        "Номенклатура".into(),
        ObjectExtras {
            hierarchical: Some(true),
            owners: vec![link("owner-1", "Контрагенты", 56)],
            based_on: vec![link("base-1", "ДокументОснование", 40)],
            input_fields: vec![
                InputFieldDef {
                    name: "Наименование".into(),
                    synonym: "Наименование".into(),
                },
                InputFieldDef {
                    name: "Артикул".into(),
                    synonym: "Артикул товара".into(),
                },
            ],
            exchange_plans: vec![link("plan-1", "Обмен с сайтом", 35)],
            ..Default::default()
        },
    );
    app.session.db.config.object_extras.insert(
        "Заказы".into(),
        ObjectExtras {
            registers: vec![link("reg-1", "ОстаткиТоваров", 28)],
            journals: vec![link("journal-1", "ЖурналЗаказов", 26)],
            input_fields: vec![InputFieldDef {
                name: "Номер".into(),
                synonym: "Номер".into(),
            }],
            sequences: vec![link("seq-1", "ПоследовательностьЗаказов", 14)],
            rights: vec![
                RoleRights {
                    role_guid: "role-1".into(),
                    role_name: "ЧтениеЗаказов".into(),
                    granted_rights: vec![
                        "aa6448f2-be0f-42ea-ba26-1af7f52b5b65".into(),
                        "b5f861d3-d9c5-45ec-98bf-0ed4d489a351".into(),
                    ],
                },
                RoleRights {
                    role_guid: "role-2".into(),
                    role_name: "ПолныеПрава".into(),
                    granted_rights: vec![
                        "aa6448f2-be0f-42ea-ba26-1af7f52b5b65".into(),
                        "33200740-82b0-4de7-8556-d3fb25ca4328".into(),
                        "99999999-9999-9999-9999-999999999999".into(),
                    ],
                },
            ],
            ..Default::default()
        },
    );
    app.session.db.config.object_extras.insert(
        "ОстаткиТоваров".into(),
        ObjectExtras {
            registrars: vec![link("doc-1", "Заказы", 40)],
            ..Default::default()
        },
    );
    // Opening the editor on the «Владельцы» page selects that page and the
    // decoded table is available to the renderer (not the empty placeholder).
    assert!(app.open_object_editor("Номенклатура", Some(ObjTabId::Owners)));
    let tabs = obj_editor::tabs_for(app.project.as_ref().unwrap(), "Номенклатура");
    let owners_page = tabs.iter().position(|t| t.id == ObjTabId::Owners).unwrap();
    assert_eq!(app.editor_page, owners_page);
    let content = obj_editor::tab_content_with_config(
        app.project.as_ref().unwrap(),
        &app.session.db.config,
        &app.editor_object,
        tabs[app.editor_page].id,
    );
    let owners = content
        .sections
        .iter()
        .find(|s| s.title == "Владельцы")
        .expect("owners section");
    assert_eq!(
        owners.rows[0].cells,
        vec!["Контрагенты", "Контрагенты (синоним)"]
    );
    assert!(content.actions.is_empty());

    let project = app.project.as_ref().unwrap();
    let cfg = &app.session.db.config;
    let cases: [(&str, ObjTabId, &str, &str, Vec<&str>); 7] = [
        (
            "Номенклатура",
            ObjTabId::Hierarchy,
            "Иерархия",
            "hierarchical",
            vec!["Да"],
        ),
        (
            "Номенклатура",
            ObjTabId::BasedOn,
            "Ввод на основании",
            "base-1",
            vec!["ДокументОснование", "ДокументОснование (синоним)"],
        ),
        (
            "Номенклатура",
            ObjTabId::InputField,
            "Поле ввода",
            "Артикул",
            vec!["Артикул", "Артикул товара"],
        ),
        (
            "Номенклатура",
            ObjTabId::DataExchange,
            "Обмен данными",
            "plan-1",
            vec!["Обмен с сайтом", "Обмен с сайтом (синоним)"],
        ),
        (
            "Заказы",
            ObjTabId::InputField,
            "Поле ввода",
            "Номер",
            vec!["Номер", "Номер"],
        ),
        (
            "Заказы",
            ObjTabId::Journals,
            "Журналы",
            "journal-1",
            vec!["ЖурналЗаказов", "ЖурналЗаказов (синоним)"],
        ),
        (
            "ОстаткиТоваров",
            ObjTabId::Registrars,
            "Регистраторы",
            "doc-1",
            vec!["Заказы", "Заказы (синоним)"],
        ),
    ];
    for (object, tab, title, id, cells) in cases {
        let content = obj_editor::tab_content_with_config(project, cfg, object, tab);
        let sec = content
            .sections
            .iter()
            .find(|s| s.title == title)
            .unwrap_or_else(|| panic!("missing section {} for {:?}", title, tab));
        if id == "hierarchical" {
            let f = sec
                .fields
                .iter()
                .find(|f| f.id == id)
                .expect("hierarchical field");
            assert_eq!(f.value, cells[0]);
            assert!(!f.editable);
        } else {
            let row = sec
                .rows
                .iter()
                .find(|r| r.id == id)
                .unwrap_or_else(|| panic!("missing row {} in {}", id, title));
            assert_eq!(row.cells, cells);
            assert!(!row.editable);
        }
    }
    // Document «Последовательности» and «Права»: sequence membership and
    // role rights decoded from CONFIG.
    let sequences =
        obj_editor::tab_content_with_config(project, cfg, "Заказы", ObjTabId::Sequences);
    let sec = sequences
        .sections
        .iter()
        .find(|s| s.title == "Последовательности")
        .expect("sequences section");
    assert_eq!(
        sec.rows[0].cells,
        vec![
            "ПоследовательностьЗаказов",
            "ПоследовательностьЗаказов (синоним)"
        ]
    );
    let rights = obj_editor::tab_content_with_config(project, cfg, "Заказы", ObjTabId::Rights);
    let sec = rights
        .sections
        .iter()
        .find(|s| s.title == "Права")
        .expect("rights section");
    assert_eq!(sec.columns, vec!["Роль", "Права"]);
    assert_eq!(
        sec.rows[0].cells,
        vec!["ЧтениеЗаказов", "Чтение, Просмотр"]
    );
    assert_eq!(
        sec.rows[1].cells,
        vec!["ПолныеПрава", "Чтение, Добавление, и ещё 1"]
    );
    // Document «Движения» includes both the posting field and decoded
    // registers; registry registrars come from the reverse document index.
    let movements =
        obj_editor::tab_content_with_config(project, cfg, "Заказы", ObjTabId::Movements);
    assert!(movements.sections.iter().any(|s| s.title == "Проведение"));
    let regs = movements
        .sections
        .iter()
        .find(|s| s.title == "Регистры")
        .expect("registers section");
    assert_eq!(regs.rows[0].cells, vec!["ОстаткиТоваров", "ОстаткиТоваров (синоним)"]);

    // Opening the editor on the «Права» page selects that page.
    assert!(app.open_object_editor("Заказы", Some(ObjTabId::Rights)));
    let tabs = obj_editor::tabs_for(app.project.as_ref().unwrap(), "Заказы");
    assert_eq!(
        app.editor_page,
        tabs.iter().position(|t| t.id == ObjTabId::Rights).unwrap()
    );
}

#[test]
fn designer_tree_and_checklist_follow_subsystem_child_guids() {
    let mut cfg = test_enterprise_config();
    cfg.subsystem_defs = vec![
        test_subsystem(
            "p1",
            "Отчеты",
            "Отчеты",
            None,
            &["Детали"],
            vec![],
            true,
            0,
        ),
        test_subsystem(
            "p2",
            "Отчеты",
            "Отчеты (служебные)",
            None,
            &["Детали"],
            vec![],
            true,
            1,
        ),
        // The wrong child (c2) is listed first to prove GUID traversal.
        test_subsystem(
            "c2",
            "Детали",
            "Детали служебные",
            Some("Отчеты"),
            &[],
            vec![test_meta_ref(56, "БанковскиеСчета", "Банковские счета")],
            false,
            usize::MAX,
        ),
        test_subsystem(
            "c1",
            "Детали",
            "Детали раздела",
            Some("Отчеты"),
            &[],
            vec![test_meta_ref(56, "ПлатежноеПоручение", "Платежное поручение")],
            false,
            usize::MAX,
        ),
    ];
    cfg.subsystem_defs[0].child_guids = vec!["c1".into()];
    cfg.subsystem_defs[1].child_guids = vec!["c2".into()];
    cfg.subsystems = vec!["Отчеты".into()];

    let ex: HashSet<String> = HashSet::from(["subsys:p1".to_string()]);
    let mut rows = Vec::new();
    push_subsystem_rows(&mut rows, &cfg, 3, &ex, "");
    assert!(rows.iter().any(|r| r.key == "subsys:p1"));
    assert!(rows.iter().any(|r| r.key == "subsys:c1"));
    assert!(rows.iter().any(|r| r.key == "subsys:p2"));
    assert!(!rows.iter().any(|r| r.key == "subsys:c2"));

    let expanded: HashSet<String> = HashSet::from(["p1".to_string(), "c1".to_string()]);
    let checks = collect_sub_check_rows(&cfg, "ПлатежноеПоручение", &expanded);
    // Both children are named «Детали»; only the GUID-linked child (c1)
    // must be present, and it is checked for its own content object.
    assert!(checks.iter().any(|r| r.guid == "c1"), "{:?}", checks.iter().map(|r| &r.guid).collect::<Vec<_>>());
    assert!(!checks.iter().any(|r| r.guid == "c2"));
    let detail = checks.iter().find(|r| r.guid == "c1").unwrap();
    assert_eq!(detail.label, "Детали");
    assert!(detail.has_children == false);
    assert!(detail.checked);
    // The same child is not checked for an object of the other subsystem.
    let service = collect_sub_check_rows(&cfg, "БанковскиеСчета", &expanded);
    let svc_row = service.iter().find(|r| r.guid == "c1").unwrap();
    assert!(!svc_row.checked);
    assert!(!service.iter().any(|r| r.guid == "c2"));
}

#[test]
fn list_menus_expose_active_print_list_action() {
    for (kind, expected) in [(0u8, MAct::PrintList), (3, MAct::PrintList), (2, MAct::PrintTable)] {
        let entry = menu_entries(kind)
            .iter()
            .find(|e| e.label == "Вывести список…")
            .unwrap_or_else(|| panic!("menu {} has no print-list item", kind));
        assert!(!entry.disabled, "menu {} print-list item must be enabled", kind);
        assert_eq!(entry.action, expected, "menu {} print action", kind);
    }
}

#[test]
fn list_report_table_uses_visible_filtered_rows_and_opens_preview() {
    report_ui::close();
    let mut app = demo_app_with_list("Заказы");
    let (title, table) = app.current_report_table().expect("docList report");
    let columns = list_columns(&app.session.list.as_ref().unwrap().model);
    assert_eq!(title, app.object_display_title("Заказы"));
    assert_eq!(table.columns, columns);
    assert_eq!(table.row_count(), 2);
    assert!(table.rows.iter().any(|r| r.iter().any(|c| c == "00000001")));
    assert!(table.rows.iter().any(|r| r.iter().any(|c| c == "Да")));
    assert!(table.rows.iter().any(|r| r.iter().any(|c| c == "Нет")));

    // Search filter is applied to the exported rows.
    app.doc_search = "00000002".into();
    let (_, filtered) = app.current_report_table().unwrap();
    assert_eq!(filtered.row_count(), 1);
    assert!(filtered.rows[0].iter().any(|c| c == "00000002"));
    assert!(filtered.rows[0].iter().any(|c| c == "Нет"));

    // The «Вывести список…» menu action opens the preview window.
    app.activate_menu_item(MAct::PrintList, 1.0);
    assert!(report_ui::is_open());
    let (preview_title, preview_table) = report_ui::current().expect("preview open");
    assert_eq!(preview_title, title);
    assert_eq!(preview_table, filtered);
    report_ui::close();
    assert!(!report_ui::is_open());

    // Catalog list: search and «marked only» filters reach the table.
    let mut app = demo_app_with_list("Номенклатура");
    app.doc_search = "ДТест".into();
    let (_, catalog_table) = app.current_report_table().unwrap();
    assert_eq!(
        catalog_table.columns,
        list_columns(&app.session.list.as_ref().unwrap().model)
    );
    assert_eq!(catalog_table.row_count(), 1);
    assert!(catalog_table.rows[0].iter().any(|c| c.contains("ДТест")));
    app.doc_search.clear();
    app.catalog_filter_marked = true;
    let (_, marked) = app.current_report_table().unwrap();
    assert_eq!(marked.row_count(), 0);
    app.catalog_filter_marked = false;
    app.session
        .db
        .catalog_item_mut("Номенклатура", "000000001")
        .unwrap()
        .marked = true;
    app.reload_current_list();
    app.catalog_filter_marked = true;
    let (_, marked) = app.current_report_table().unwrap();
    assert_eq!(marked.row_count(), 1);
    assert!(marked.rows[0].iter().any(|c| c.contains("Демо-товар")));

    // Register list table uses its real columns and visible rows.
    let reg = remove_1c::forms::RegisterListForm::open(&app.session.db, "ОстаткиТоваров");
    if let Ok(reg) = reg {
        let reg_columns = list_columns(&reg.list.model);
        app.register_list = Some(reg);
        let (_, reg_table) = app.current_report_table().expect("register report");
        assert_eq!(reg_table.columns, reg_columns);
        app.register_list = None;
    }
}

#[test]
fn report_preview_exports_csv_and_html_to_directory() {
    report_ui::close();
    let mut app = demo_app_with_list("Заказы");
    assert!(app.open_report_preview());
    assert!(report_ui::is_open());
    let (title, table) = report_ui::current().expect("preview contents");
    assert_eq!(table.row_count(), 2);
    report_ui::close();
    assert!(!report_ui::is_open());

    let dir = std::env::temp_dir().join(format!(
        "remove1c-report-ui-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    report_ui::open_with_dir(title.clone(), table.clone(), dir.clone());
    assert!(report_ui::is_open());

    let csv_path = report_ui::save_current_csv().expect("CSV export");
    assert!(csv_path.starts_with(&dir));
    assert_eq!(csv_path.extension().and_then(|s| s.to_str()), Some("csv"));
    let bytes = std::fs::read(&csv_path).unwrap();
    assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF]);
    let csv = String::from_utf8(bytes).unwrap();
    assert!(csv.starts_with(&format!(
        "\u{feff}{}\r\n",
        table.columns.join(",")
    )));
    assert!(csv.contains("00000001"));

    let html_path = report_ui::save_current_html().expect("HTML export");
    assert!(html_path.starts_with(&dir));
    assert_eq!(html_path.extension().and_then(|s| s.to_str()), Some("html"));
    let html = std::fs::read_to_string(&html_path).unwrap();
    assert!(html.contains("<table>"));
    assert!(html.contains("<th>"));
    assert!(html.contains("00000001"));
    assert!(html.contains(&format!("<title>{}</title>", title)));
    assert!(html.contains(&format!("<h1>{}</h1>", title)));
    assert!(html.contains("@page{size:A4;margin:12mm}"));
    assert!(html.contains("thead{display:table-header-group}"));
    assert!(html.contains("tr{break-inside:avoid;page-break-inside:avoid}"));

    let xml_path = report_ui::save_current_spreadsheet_xml().expect("XML export");
    assert!(xml_path.starts_with(&dir));
    assert_eq!(xml_path.extension().and_then(|s| s.to_str()), Some("xml"));
    let xml = std::fs::read_to_string(&xml_path).unwrap();
    assert!(xml.contains("<?mso-application progid=\"Excel.Sheet\"?>"));
    assert!(xml.contains("<Worksheet ss:Name="));
    assert!(xml.contains("00000001"));

    // A second save gets a fresh file name instead of overwriting the first.
    let csv_path2 = report_ui::save_current_csv().expect("second CSV export");
    assert_ne!(csv_path2, csv_path);
    assert!(csv_path2.exists());

    let state = report_ui::current_state().expect("preview still open");
    assert!(state.status.as_ref().map(|(err, _)| !*err).unwrap_or(false));

    // The egui window draws without closing the preview.
    let ctx = egui::Context::default();
    run_pass_clear(&ctx, egui::RawInput::default(), |ctx| report_ui::draw(ctx));
    assert!(report_ui::is_open());

    // Esc closes the preview.
    let key_ev = egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: Some(egui::Key::Escape),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![key_ev],
            ..Default::default()
        },
        |ctx| {
            assert!(report_ui::handle_escape(ctx));
        },
    );
    assert!(!report_ui::is_open());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn generic_item_keeps_empty_tabular_sections_visible() {
    let mut app = demo_app_with_list("Заказы");
    app.create_doc_gui();
    let tables = app.generic_item_tables();
    let (_, rows, cols) = tables
        .iter()
        .find(|(section, _, _)| section == "Товары")
        .expect("empty tabular section must stay visible");
    assert!(rows.is_empty());
    assert!(!cols.is_empty());
    assert!(cols.iter().any(|c| c == "Номенклатура"));

    // The «Добавить» button path creates the first row in a new section.
    let idx = app.session.item_add_row("Товары").unwrap();
    assert_eq!(idx, 0);
    let tables = app.generic_item_tables();
    let (_, rows, _) = tables
        .iter()
        .find(|(section, _, _)| section == "Товары")
        .unwrap();
    assert_eq!(rows.len(), 1);

    // Deleting the last row keeps the section (and its Add button) present.
    app.session
        .item
        .as_mut()
        .unwrap()
        .remove_table_row("Товары", 0)
        .unwrap();
    let tables = app.generic_item_tables();
    let (_, rows, cols) = tables
        .iter()
        .find(|(section, _, _)| section == "Товары")
        .expect("section stays visible after deleting the last row");
    assert!(rows.is_empty());
    assert!(!cols.is_empty());
}

#[test]
fn f2_is_handled_by_enterprise_screen_without_query_constructor_conflict() {
    let mut app = demo_app_with_list("Заказы");
    assert!(app.session.list.is_some());
    assert!(
        !app.f2_opens_query_constructor(),
        "open list owns F2"
    );
    let ctx = egui::Context::default();
    let key_ev = egui::Event::Key {
        key: egui::Key::F2,
        physical_key: Some(egui::Key::F2),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![key_ev],
            ..Default::default()
        },
        |ctx| app.handle_keys(ctx, 1.0),
    );
    assert!(app.session.item.is_some(), "F2 opens the item in docList");
    assert!(!app.query_window_open);
    assert!(
        !app.f2_opens_query_constructor(),
        "open item form owns F2 as well"
    );

    let mut catalog = demo_app_with_list("Номенклатура");
    assert!(!catalog.f2_opens_query_constructor());
    catalog.doc_search_focus = false;
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::F2,
                physical_key: Some(egui::Key::F2),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        },
        |ctx| catalog.handle_keys(ctx, 1.0),
    );
    assert!(catalog.session.item.is_some());

    // With no active enterprise screen (and in the configurator) F2 still
    // belongs to the query constructor.
    let mut home = App::blank();
    home.session = Session::new();
    home.mode_designer = false;
    assert!(home.f2_opens_query_constructor());
    home.mode_designer = true;
    assert!(home.f2_opens_query_constructor());
}

#[test]
fn doc_item_ctrl_f_focuses_tabular_search_and_delete_prompt_matches_action() {
    let mut app = demo_app_with_list("Заказы");
    app.activate_menu_item(MAct::EditDoc, 1.0);
    app.tab_search_focus = false;
    let ctx = egui::Context::default();
    let key_ev = egui::Event::Key {
        key: egui::Key::F,
        physical_key: Some(egui::Key::F),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        },
    };
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![key_ev],
            ..Default::default()
        },
        |ctx| app.handle_keys(ctx, 1.0),
    );
    assert!(app.tab_search_focus);
    assert_eq!(
        enterprise::catalog_delete_prompt("Товар"),
        "Удалить \"Товар\"?"
    );
}

#[test]
fn designer_panel_controls_have_hit_rects_and_pin_toggle() {
    use designer_skin::PanelActionIcon;
    let x = 0.0;
    let y = 0.0;
    let panel_w = designer_skin::PANEL_W;
    let pin = designer_skin::panel_pin_rect(x, y, panel_w);
    let close = designer_skin::panel_close_rect(x, y, panel_w);
    assert_eq!(pin.top(), y + designer_skin::HEADER_Y);
    assert_eq!(close.top(), y + designer_skin::HEADER_Y);
    assert!(pin.right() <= close.left(), "pin and close must not overlap");
    assert!(close.right() <= panel_w);
    // Right-anchored header controls follow a resized panel.
    let pin_wide = designer_skin::panel_pin_rect(x, y, panel_w + 150.0);
    assert_eq!(pin_wide.left() - pin.left(), 150.0);
    // Search clear button lies inside the right edge of the panel field.
    let search = designer_skin::panel_search_rect(x, y, panel_w);
    let clear = designer_skin::panel_search_clear_rect(x, y, panel_w);
    assert!(clear.left() >= search.left());
    assert!(clear.right() <= search.right());
    assert!(clear.top() >= search.top() && clear.bottom() <= search.bottom());
    let narrow_clear = designer_skin::panel_search_clear_rect(x, y, 190.0);
    assert!(narrow_clear.left() < clear.left());
    // Toolbar combo clear lies inside the combo box.
    let combo = egui::Rect::from_min_size(egui::pos2(x + 305.0, y + 49.0), egui::vec2(150.0, 19.0));
    let tclear = designer_skin::toolbar_search_clear_rect(x, y);
    assert!(tclear.left() >= combo.left() && tclear.right() <= combo.right());
    assert!(tclear.top() >= combo.top() && tclear.bottom() <= combo.bottom());
    // All six action-band icons are hit-testable, ordered and non-overlapping.
    let mut last_right = f32::NEG_INFINITY;
    for icon in PanelActionIcon::ALL {
        let r = designer_skin::panel_action_icon_rect(icon, x, y);
        assert!(r.left() >= last_right, "{:?} overlaps the previous icon", icon);
        assert_eq!(r.top(), y + designer_skin::ACTIONS_Y);
        assert!(!icon.hint().is_empty());
        assert_eq!(
            designer_skin::panel_action_icon_at(r.center(), x, y, panel_w),
            Some(icon)
        );
        last_right = r.right();
    }
    // Icons outside the current panel width are not clickable.
    assert_eq!(
        designer_skin::panel_action_icon_at(
            egui::pos2(x + panel_w - 1.0, y + designer_skin::ACTIONS_Y + 5.0),
            x,
            y,
            panel_w,
        ),
        None
    );
    // Pin toggle persists in egui temp memory and toggles both ways.
    let ctx = egui::Context::default();
    assert!(!super::designer_ui::designer_panel_pinned(&ctx));
    super::designer_ui::set_designer_panel_pinned(&ctx, true);
    assert!(super::designer_ui::designer_panel_pinned(&ctx));
    super::designer_ui::set_designer_panel_pinned(&ctx, false);
    assert!(!super::designer_ui::designer_panel_pinned(&ctx));
}

#[test]
fn designer_tree_scrollbar_arrows_track_and_thumb_drag() {
    let mut app = designer_app_with_demo();
    let x = 10.0;
    let y = 20.0;
    let client_bottom = 720.0;
    let panel_w = designer_skin::PANEL_W;
    let tree_top = y + designer_skin::TREE_ROWS_Y;
    let tree_h = client_bottom - 1.0 - tree_top;
    let content_h = 2000.0;
    let max_scroll = (content_h - tree_h).max(0.0);
    let geom = designer_skin::tree_scrollbar_geom(
        x,
        y,
        client_bottom,
        panel_w,
        0.0,
        max_scroll,
        content_h,
        tree_h,
    );
    assert!(geom.hit_rect.width() > 0.0);
    assert!(geom.up_rect.bottom() <= geom.track_rect.top());
    assert!(geom.down_rect.top() >= geom.track_rect.bottom());
    assert!(geom.down_rect.bottom() <= client_bottom);
    assert!(geom.thumb_rect != egui::Rect::NOTHING);
    assert_eq!(geom.thumb_rect.top(), geom.track_top);

    // Arrow buttons scroll by TREE_SCROLL_STEP and clamp at both ends.
    app.designer_scroll = 0.0;
    assert!(app.designer_scrollbar_click(geom.down_rect.center(), &geom, tree_h));
    assert_eq!(
        app.designer_scroll,
        super::designer_ui::TREE_SCROLL_STEP
    );
    assert!(app.designer_scrollbar_click(geom.up_rect.center(), &geom, tree_h));
    assert_eq!(app.designer_scroll, 0.0);
    assert!(app.designer_scrollbar_click(geom.up_rect.center(), &geom, tree_h));
    assert_eq!(app.designer_scroll, 0.0);

    // Clicking the track below the thumb scrolls by a page.
    let below = egui::pos2(geom.track_rect.center().x, geom.track_rect.bottom() - 2.0);
    assert!(app.designer_scrollbar_click(below, &geom, tree_h));
    let page = (tree_h * 0.9).max(designer_skin::TREE_ROW_H);
    assert_eq!(app.designer_scroll, page.min(max_scroll));

    // The thumb moves proportionally with scroll.
    let geom_mid = designer_skin::tree_scrollbar_geom(
        x,
        y,
        client_bottom,
        panel_w,
        max_scroll / 2.0,
        max_scroll,
        content_h,
        tree_h,
    );
    assert!(geom_mid.thumb_rect.top() > geom.thumb_rect.top());
    assert!(geom_mid.thumb_rect.bottom() <= geom.track_bottom);

    // Without overflow the thumb disappears, but the gutter still consumes
    // clicks so rows under the scrollbar are not selected.
    let no_scroll = designer_skin::tree_scrollbar_geom(
        x,
        y,
        client_bottom,
        panel_w,
        0.0,
        0.0,
        100.0,
        tree_h,
    );
    assert_eq!(no_scroll.thumb_rect, egui::Rect::NOTHING);
    assert!(app.designer_scrollbar_click(no_scroll.hit_rect.center(), &no_scroll, tree_h));

    // Thumb drag maps pixel travel to the scroll range and clamps.
    let start_scroll = 100.0;
    let moved = App::designer_scroll_from_drag(
        start_scroll,
        200.0,
        200.0 + geom.thumb_travel / 2.0,
        max_scroll,
        geom.thumb_travel,
    );
    assert!((moved - (start_scroll + max_scroll / 2.0)).abs() < 0.01);
    assert_eq!(
        App::designer_scroll_from_drag(start_scroll, 200.0, 10_000.0, max_scroll, geom.thumb_travel),
        max_scroll
    );
    assert_eq!(
        App::designer_scroll_from_drag(start_scroll, 200.0, -10_000.0, max_scroll, geom.thumb_travel),
        0.0
    );
}

#[test]
fn designer_search_shortcut_clear_and_object_editor_minimize_restore() {
    let ctx = egui::Context::default();
    let mut app = designer_app_with_demo();
    app.config_open = false;
    app.designer_search_focus = false;
    let key_ev = egui::Event::Key {
        key: egui::Key::M,
        physical_key: Some(egui::Key::M),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers {
            ctrl: true,
            command: true,
            alt: true,
            ..Default::default()
        },
    };
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![key_ev],
            ..Default::default()
        },
        |ctx| app.handle_project_keys(ctx, 1.0),
    );
    assert!(app.config_open, "Ctrl+Alt+M opens the closed configuration panel");
    assert!(app.designer_search_focus, "Ctrl+Alt+M focuses the tree search");
    app.designer_search = "ном".into();
    app.designer_search_focus = false;
    app.clear_designer_search();
    assert!(app.designer_search.is_empty());
    assert!(app.designer_search_focus);

    // The object-window «−» button minimizes to the title bar and a click on
    // the minimized title restores the window; «✕» still closes it.
    let mut app = designer_app_with_demo();
    assert!(app.open_object_editor("Номенклатура", None));
    let mut hit = EditorHit::default();
    hit.rect = egui::Rect::from_min_size(egui::pos2(100.0, 100.0), egui::vec2(600.0, 600.0));
    hit.title_rect = egui::Rect::from_min_size(egui::pos2(100.0, 100.0), egui::vec2(600.0, 24.0));
    // Same right-aligned title buttons as draw_object_editor:
    // bx = right - 2 - 3 * 22 = 632 -> min 632..654, max 654..676, close 676..698.
    hit.min_btn = egui::Rect::from_min_size(egui::pos2(632.0, 100.0), egui::vec2(22.0, 24.0));
    hit.max_btn = egui::Rect::from_min_size(egui::pos2(654.0, 100.0), egui::vec2(22.0, 24.0));
    hit.close_btn = egui::Rect::from_min_size(egui::pos2(676.0, 100.0), egui::vec2(22.0, 24.0));
    let min_pos = hit.min_btn.center();
    assert!(!app.object_editor_minimized(&ctx));
    app.handle_object_editor_click(&hit, min_pos, 2.0, &ctx);
    assert!(app.editor_open, "minimize must not close the object window");
    assert!(app.object_editor_minimized(&ctx));
    let title_pos = egui::pos2(200.0, 110.0);
    app.handle_object_editor_click(&hit, title_pos, 3.0, &ctx);
    assert!(app.editor_open);
    assert!(!app.object_editor_minimized(&ctx));
    let close_pos = hit.close_btn.center();
    app.handle_object_editor_click(&hit, close_pos, 4.0, &ctx);
    assert!(!app.editor_open);
}

// ---- W7: modeled users, login dialog and GUI rights -----------------------

fn app_with_modeled_enterprise_users() -> App {
    use remove_1c::core::{CatalogItem, Db};
    use remove_1c::meta::rights::{Right, Role, User};
    let mut db = Db::new(test_enterprise_config());
    db.catalogs.insert(
        "БанковскиеСчета".into(),
        vec![CatalogItem {
            code: "001".into(),
            description: "Основной счёт".into(),
            ..Default::default()
        }],
    );
    let mut admin = Role::new("ПолныеПрава");
    admin.grant(Right::Administration);
    db.rights_mut().add_role(admin).unwrap();
    let mut reader = Role::new("Чтение");
    for object in [
        "БанковскиеСчета",
        "ПлатежноеПоручение",
        "КурсыВалют",
        "Оборотка",
    ] {
        reader.grant_object(object, Right::Read);
    }
    db.rights_mut().add_role(reader).unwrap();
    db.rights_mut().add_role(Role::new("Пустая")).unwrap();
    db.rights_mut()
        .add_user(User::new("Админ").with_role("ПолныеПрава"))
        .unwrap();
    db.rights_mut()
        .add_user(User::new("Иванов").with_role("Чтение"))
        .unwrap();
    db.rights_mut()
        .add_user(User::new("Уволенный").with_role("Чтение").disabled())
        .unwrap();
    db.rights_mut()
        .add_user(User::new("БезПрав").with_role("Пустая"))
        .unwrap();
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::with_db(db);
    app.enterprise_commands = Vec::new();
    app.reset_enterprise_shell();
    app
}

fn rights_gui_model() -> ConfigModel {
    use remove_1c::meta::rights::Right;
    let mut model = ConfigModel::new("Права", "Права");
    model.add_catalog("Товары", "Товары").unwrap();
    model.add_catalog("Закрытый", "Закрытый").unwrap();
    model.add_document("Заказы", "Заказы").unwrap();
    model.add_role("Бухгалтер").unwrap();
    for right in [Right::Read, Right::Insert, Right::Update, Right::Post] {
        model
            .grant_role_right("Бухгалтер", "Товары", right)
            .unwrap();
        model
            .grant_role_right("Бухгалтер", "Заказы", right)
            .unwrap();
    }
    model.add_role("Наблюдатель").unwrap();
    model
        .grant_role_right("Наблюдатель", "Товары", Right::Read)
        .unwrap();
    model
        .grant_role_right("Наблюдатель", "Заказы", Right::Read)
        .unwrap();
    model.add_role("Администратор").unwrap();
    model
        .add_user_with_roles("Бухгалтер", "Петрова Анна", ["Бухгалтер"])
        .unwrap();
    model
        .add_user_with_roles("Наблюдатель", "Сидоров Иван", ["Наблюдатель"])
        .unwrap();
    model
        .add_user_with_roles("Администратор", "Администратор", ["Администратор"])
        .unwrap();
    model
}

#[test]
fn enterprise_users_use_only_enabled_modeled_users_when_configured() {
    use remove_1c::core::{CatalogItem, Db, InformationRecord, RowMap};
    use remove_1c::meta::rights::{Right, Role, User};
    use std::collections::BTreeMap;
    let mut cfg = test_enterprise_config();
    cfg.objects.clear();
    cfg.subsystem_defs.clear();
    cfg.subsystems.clear();
    let mut db = Db::new(cfg);
    db.catalogs.insert(
        "Пользователи".into(),
        vec![CatalogItem {
            description: "Каталожный".into(),
            ..Default::default()
        }],
    );
    db.information_registers.insert(
        "ПользователиИнформационнойБазы".into(),
        vec![InformationRecord {
            recorder: None,
            period: None,
            dims: RowMap::from([(
                "Наименование".into(),
                Value::String("ИзРегистра".into()),
            )]),
            resources: RowMap::new(),
        }],
    );
    db.set_session_context("Сессия", "20260101120000");
    let mut role = Role::new("Чтение");
    role.grant_object("БанковскиеСчета", Right::Read);
    db.rights_mut().add_role(role).unwrap();
    db.rights_mut()
        .add_user(User::new("Иванов").with_role("Чтение"))
        .unwrap();
    db.rights_mut()
        .add_user(User::new("Пётр").with_role("Чтение"))
        .unwrap();
    db.rights_mut()
        .add_user(User::new("Уволенный").with_role("Чтение").disabled())
        .unwrap();
    assert_eq!(
        enterprise_users(&db),
        vec!["Иванов".to_string(), "Пётр".to_string()],
        "modeled active users only; disabled, catalog/register and session names are ignored"
    );
    // When every modeled user is disabled the dialog list is empty (no fallback).
    for name in ["Иванов", "Пётр"] {
        db.rights_mut().user_mut(name).unwrap().disabled = true;
    }
    assert!(enterprise_users(&db).is_empty());
}

#[test]
fn enterprise_login_dialog_uses_session_errors_and_switch_user() {
    let mut app = app_with_modeled_enterprise_users();
    {
        let shell = app.enterprise_shell.as_ref().unwrap();
        assert!(shell.user.is_none());
        assert_eq!(
            shell.users,
            vec![
                "Админ".to_string(),
                "БезПрав".to_string(),
                "Иванов".to_string()
            ]
        );
        assert!(shell.login_error.is_none());
    }

    // Unknown user appended to the list is rejected by Session::login.
    let unknown = {
        let shell = app.enterprise_shell.as_mut().unwrap();
        shell.users.push("Неизвестный".into());
        shell.users.len() - 1
    };
    app.confirm_ent_login(unknown);
    {
        let shell = app.enterprise_shell.as_ref().unwrap();
        assert!(shell.user.is_none());
        let err = shell.login_error.as_deref().expect("login error");
        assert!(err.contains("Неизвестный") && err.contains("не найден"), "{}", err);
    }
    assert!(app.session.current_user().is_none());

    // Disabled user: dialog stays open with a clear error.
    let disabled = {
        let shell = app.enterprise_shell.as_mut().unwrap();
        shell.users.push("Уволенный".into());
        shell.users.len() - 1
    };
    app.confirm_ent_login(disabled);
    {
        let shell = app.enterprise_shell.as_ref().unwrap();
        assert!(shell.user.is_none());
        let err = shell.login_error.as_deref().expect("disabled error");
        assert!(err.contains("Уволенный") && err.contains("отключён"), "{}", err);
    }
    assert!(app.session.current_user().is_none());

    // Successful login by a case-insensitive alias stores the canonical name.
    let ivanov = {
        let shell = app.enterprise_shell.as_mut().unwrap();
        let pos = shell.users.iter().position(|u| u == "Иванов").unwrap();
        shell.users[pos] = "иванов".into();
        pos
    };
    app.confirm_ent_login(ivanov);
    {
        let shell = app.enterprise_shell.as_ref().unwrap();
        assert_eq!(shell.user.as_deref(), Some("Иванов"));
        assert!(shell.login_error.is_none());
    }
    assert_eq!(app.session.current_user(), Some("Иванов"));
    assert_eq!(app.session.db.session_user(), "Иванов");
    assert!(!app.session.db.session_date().is_empty());

    // Switch user: persists favorites/history, logs out and refreshes users.
    let dir = std::env::temp_dir().join(format!(
        "remove1c-ent-switch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let state_file = dir.join("enterprise_state.txt");
    app.enterprise_state_path = Some(state_file.clone());
    let section = EntPlace::Section {
        id: "БанкИКасса".into(),
        title: "Банк и касса".into(),
    };
    assert!(app.ent_toggle_favorite(section.clone()));
    app.ent_activate_section(1);
    app.ent_open_item(&test_ent_item("БанковскиеСчета", EntItemKind::Catalog));
    assert!(app.session.list.is_some());
    app.ent_switch_user();
    assert!(app.session.current_user().is_none());
    assert!(app.session.db.current_user().is_none());
    assert!(app.session.list.is_none());
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert!(shell.user.is_none());
    assert_eq!(shell.login_sel, 0);
    assert!(shell.login_error.is_none());
    assert_eq!(shell.active, 0);
    assert!(shell.page.is_none());
    assert_eq!(shell.scroll, 0.0);
    assert!(shell.favorites.is_empty() && shell.history.is_empty());
    assert_eq!(
        shell.users,
        vec![
            "Админ".to_string(),
            "БезПрав".to_string(),
            "Иванов".to_string()
        ],
        "switch refreshes the active modeled users"
    );
    let saved = parse_enterprise_state(&std::fs::read_to_string(&state_file).unwrap());
    let ivanov_places = saved.get("Иванов").expect("Иванов places persisted");
    assert!(ivanov_places.favorites.contains(&section));
    assert!(!ivanov_places.history.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn enterprise_login_without_available_users_shows_error_without_panic() {
    let mut app = app_with_modeled_enterprise_users();
    {
        let shell = app.enterprise_shell.as_mut().unwrap();
        shell.users.clear();
        shell.login_sel = 0;
    }
    app.confirm_ent_login(0);
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert!(shell.user.is_none());
    assert!(shell
        .login_error
        .as_deref()
        .map(|e| e.contains("Нет доступных пользователей"))
        .unwrap_or(false));
    assert!(app.session.current_user().is_none());

    // The menu now exposes the fifth «Сменить пользователя» row.
    let window = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
    let menu = ent_top_panel_rect(window, EntTopPanel::Menu, 5);
    let rows = ent_top_panel_row_rects(menu, EntTopPanel::Menu, 5);
    assert_eq!(rows.len(), 5);
    for r in &rows {
        assert!(menu.contains(r.center()));
    }
}

#[test]
fn enterprise_shell_object_open_respects_read_rights_and_shows_error() {
    let mut app = app_with_modeled_enterprise_users();
    let no_rights = app
        .enterprise_shell
        .as_ref()
        .unwrap()
        .users
        .iter()
        .position(|u| u == "БезПрав")
        .unwrap();
    app.confirm_ent_login(no_rights);
    assert_eq!(app.session.current_user(), Some("БезПрав"));
    app.toast_lines = None;
    app.ent_open_item(&test_ent_item("БанковскиеСчета", EntItemKind::Catalog));
    assert!(app.session.list.is_none());
    let msg = app.toast_lines.as_ref().expect("catalog refusal toast").1.clone();
    assert!(msg.contains("Нет прав") && msg.contains("Чтение"), "{}", msg);

    app.toast_lines = None;
    app.ent_open_item(&test_ent_item("КурсыВалют", EntItemKind::Register));
    assert!(app.register_list.is_none());
    assert!(app.toast_lines.as_ref().unwrap().1.contains("Нет прав"));

    app.toast_lines = None;
    app.ent_open_item(&test_ent_item("Оборотка", EntItemKind::Report));
    assert!(app.enterprise_shell.as_ref().unwrap().page.is_none());
    assert!(app.toast_lines.as_ref().unwrap().1.contains("Нет прав"));

    // A reader role may open the report page and the catalog list.
    let reader = app
        .enterprise_shell
        .as_ref()
        .unwrap()
        .users
        .iter()
        .position(|u| u == "Иванов")
        .unwrap();
    app.confirm_ent_login(reader);
    app.ent_open_item(&test_ent_item("Оборотка", EntItemKind::Report));
    assert_eq!(
        app.enterprise_shell
            .as_ref()
            .unwrap()
            .page
            .as_ref()
            .map(|p| p.name.as_str()),
        Some("Оборотка")
    );
    app.ent_open_item(&test_ent_item("БанковскиеСчета", EntItemKind::Catalog));
    assert_eq!(
        app.current_list_object().map(|(n, _)| n),
        Some("БанковскиеСчета".to_string())
    );
}

#[test]
fn enterprise_gui_rights_allow_and_refuse_create_post_delete() {
    let model = rights_gui_model();
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::from_model(&model).unwrap();

    // Anonymous: ListForm::open is denied and the GUI path reports it.
    let err = remove_1c::forms::ListForm::open(&app.session.db, "Заказы").unwrap_err();
    assert!(err.to_string().contains("has no right Read"), "{}", err);
    app.open_enterprise_object(&EnterpriseCommand {
        name: "Заказы".into(),
        title: "Заказы".into(),
        kind: EnterpriseObjectKind::Document,
    });
    assert!(app.session.list.is_none());
    let msg = app.toast_lines.as_ref().expect("open refusal toast").1.clone();
    assert!(msg.contains("Нет прав") && msg.contains("Чтение"), "{}", msg);
    app.toast_lines = None;

    // Accountant (no Delete): may create/write/post, may not delete or mark.
    app.session.login("бухгалтер").unwrap();
    let (ok, detail) = app.session.apply_op("enterprise.openSection", "", "Товары");
    assert!(ok, "{}", detail);
    assert!(app.begin_catalog_gui(None));
    app.session
        .item_set_field("Наименование", Value::String("Товар 1".into()))
        .unwrap();
    app.activate_menu_item(MAct::Write, 1.0);
    assert_eq!(app.session.db.catalog_items("Товары").len(), 1);
    let code = app.session.db.catalog_items("Товары")[0].code.clone();
    app.activate_menu_item(MAct::ShowInList, 2.0);
    assert_eq!(app.session.kind(), "catalogList");
    app.cat_sel = 0;
    app.toast_lines = None;
    app.activate_menu_item(MAct::DeleteDoc, 3.0);
    assert!(
        app.session.db.catalog_item("Товары", &code).is_some(),
        "delete without Delete right must not change data"
    );
    let msg = app.toast_lines.as_ref().expect("delete refusal toast").1.clone();
    assert!(
        msg.contains("Нет прав") && msg.contains("Удаление"),
        "{}",
        msg
    );
    app.toast_lines = None;
    app.cat_sel = 0;
    app.activate_menu_item(MAct::ToggleMark, 4.0);
    assert!(!app.session.db.catalog_item("Товары", &code).unwrap().marked);
    assert!(app
        .toast_lines
        .as_ref()
        .map(|t| t.1.contains("Нет прав"))
        .unwrap_or(false));
    app.toast_lines = None;

    // Documents: create, write and post are allowed for the accountant.
    let (ok, detail) = app.session.apply_op("enterprise.openSection", "", "Заказы");
    assert!(ok, "{}", detail);
    app.create_doc_gui();
    assert!(app.session.item.is_some(), "accountant can create a document");
    app.activate_menu_item(MAct::Write, 5.0);
    assert_eq!(app.session.db.documents("Заказы").len(), 1);
    let posted_number = app.session.item_number();
    // Deleting a tabular row requires Delete (the accountant has none).
    app.toast_lines = None;
    app.activate_menu_item(MAct::DeleteRow, 5.5);
    let msg = app
        .toast_lines
        .as_ref()
        .expect("row delete refusal toast")
        .1
        .clone();
    assert!(
        msg.contains("Нет прав") && msg.contains("Удаление"),
        "{}",
        msg
    );
    app.toast_lines = None;
    app.activate_menu_item(MAct::Post, 6.0);
    assert!(app
        .session
        .db
        .document("Заказы", &posted_number)
        .unwrap()
        .posted);
    app.activate_menu_item(MAct::ShowInList, 7.0);
    // Second document stays unposted for the observer refusal check.
    app.create_doc_gui();
    app.activate_menu_item(MAct::Write, 7.5);
    let unposted_number = app.session.item_number();
    assert!(!app
        .session
        .db
        .document("Заказы", &unposted_number)
        .unwrap()
        .posted);
    app.activate_menu_item(MAct::ShowInList, 7.7);

    // Observer (Read only): create, post, delete and row editing are refused.
    app.session.logout();
    app.session.login("наблюдатель").unwrap();
    let (ok, detail) = app.session.apply_op("enterprise.openSection", "", "Заказы");
    assert!(ok, "{}", detail);
    app.toast_lines = None;
    app.create_doc_gui();
    assert!(app.session.item.is_none());
    let msg = app.toast_lines.as_ref().expect("create refusal toast").1.clone();
    assert!(
        msg.contains("Нет прав") && msg.contains("Добавление"),
        "{}",
        msg
    );
    assert_eq!(app.session.db.documents("Заказы").len(), 2);
    app.toast_lines = None;
    let sel = app
        .doc_rows()
        .iter()
        .position(|r| r.number == unposted_number)
        .unwrap();
    app.doc_sel = sel;
    app.activate_menu_item(MAct::Post, 9.0);
    assert!(!app
        .session
        .db
        .document("Заказы", &unposted_number)
        .unwrap()
        .posted);
    let msg = app.toast_lines.as_ref().expect("post refusal toast").1.clone();
    assert!(
        msg.contains("Нет прав") && msg.contains("Проведение"),
        "{}",
        msg
    );
    app.toast_lines = None;
    app.activate_menu_item(MAct::DeleteDoc, 10.0);
    assert!(!app
        .session
        .db
        .document("Заказы", &unposted_number)
        .unwrap()
        .marked);
    assert!(app.toast_lines.is_some());
    app.toast_lines = None;
    // Opening an existing item is allowed by Read; changing rows needs Update.
    assert!(app.open_doc_gui(&unposted_number));
    app.toast_lines = None;
    app.activate_menu_item(MAct::Add, 10.5);
    let msg = app.toast_lines.as_ref().expect("row refusal toast").1.clone();
    assert!(
        msg.contains("Нет прав") && msg.contains("Изменение"),
        "{}",
        msg
    );
    app.activate_menu_item(MAct::ShowInList, 10.7);
    // Catalog creation is refused without Insert.
    let (ok, detail) = app.session.apply_op("enterprise.openSection", "", "Товары");
    assert!(ok, "{}", detail);
    app.toast_lines = None;
    assert!(!app.begin_catalog_gui(None));
    assert!(app.session.item.is_none());
    assert!(app
        .toast_lines
        .as_ref()
        .map(|t| t.1.contains("Нет прав"))
        .unwrap_or(false));
    app.toast_lines = None;

    // No Read on "Закрытый": opening it shows an error and opens no screen.
    app.open_enterprise_object(&EnterpriseCommand {
        name: "Закрытый".into(),
        title: "Закрытый".into(),
        kind: EnterpriseObjectKind::Catalog,
    });
    assert!(app.session.list.is_none());
    assert!(app
        .toast_lines
        .as_ref()
        .map(|t| t.1.contains("Нет прав"))
        .unwrap_or(false));
    app.toast_lines = None;

    // Administrator: all rights including Delete.
    app.session.logout();
    app.session.login("администратор").unwrap();
    let (ok, detail) = app.session.apply_op("enterprise.openSection", "", "Товары");
    assert!(ok, "{}", detail);
    app.cat_sel = 0;
    app.activate_menu_item(MAct::DeleteDoc, 11.0);
    assert!(app.session.db.catalog_item("Товары", &code).is_none());
    assert!(app
        .toast_lines
        .as_ref()
        .map(|t| t.0 != "Ошибка")
        .unwrap_or(true));
}

#[test]
fn enterprise_shell_draws_empty_login_dialog_and_menu_switch_click() {
    let ctx = egui::Context::default();
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
    let mut app = app_with_modeled_enterprise_users();
    // Empty user list with an error paints without panicking.
    {
        let shell = app.enterprise_shell.as_mut().unwrap();
        shell.users.clear();
        shell.login_error = Some("Нет доступных пользователей для входа".into());
    }
    run_pass_clear(&ctx, egui::RawInput::default(), |ctx| {
        let p = ctx.layer_painter(egui::LayerId::background());
        app.draw_enterprise_shell(&p, rect, ctx, None, false, false, 1.0);
    });
    assert!(app.enterprise_shell.as_ref().unwrap().user.is_none());

    // A click on the ☰ menu row «Сменить пользователя» logs out.
    let mut app = app_with_modeled_enterprise_users();
    let idx = app
        .enterprise_shell
        .as_ref()
        .unwrap()
        .users
        .iter()
        .position(|u| u == "Иванов")
        .unwrap();
    app.confirm_ent_login(idx);
    assert_eq!(app.session.current_user(), Some("Иванов"));
    app.enterprise_shell.as_mut().unwrap().top_panel = EntTopPanel::Menu;
    let menu = ent_top_panel_rect(rect, EntTopPanel::Menu, 5);
    let rows = ent_top_panel_row_rects(menu, EntTopPanel::Menu, 5);
    let switch_pos = rows[4].center();
    run_pass_clear(&ctx, egui::RawInput::default(), |ctx| {
        let p = ctx.layer_painter(egui::LayerId::background());
        app.draw_enterprise_shell(
            &p,
            rect,
            ctx,
            Some(switch_pos),
            true,
            false,
            1.0,
        );
    });
    assert!(app.session.current_user().is_none());
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert!(shell.user.is_none());
    assert_eq!(shell.login_sel, 0);
    assert!(shell.login_error.is_none());
}


fn layout_button_item(name: &str, parent: Option<usize>) -> remove_1c::meta::form_layout::FormLayoutElement {
    remove_1c::meta::form_layout::FormLayoutElement {
        tag: 29,
        name: name.into(),
        parent,
        ..Default::default()
    }
}

fn app_with_configured_item(
    module: &str,
    elements: Vec<remove_1c::meta::form_layout::FormLayoutElement>,
) -> App {
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::new();
    let layout = remove_1c::meta::form_layout::FormLayout {
        elements,
        module: module.to_string(),
        ..Default::default()
    };
    let meta = remove_1c::meta::FormMeta {
        name: "ФормаЭлемента".into(),
        kind: FormKind::Item,
        module: module.to_string(),
        layout: Some(layout),
    };
    if let Some(obj) = app
        .session
        .db
        .config
        .objects
        .iter_mut()
        .find(|o| o.name == "Номенклатура")
    {
        obj.forms.retain(|f| f.kind != FormKind::Item);
        obj.forms.push(meta);
    }
    let item = ItemForm::new_catalog(&app.session.db, "Номенклатура").unwrap();
    app.session.item = Some(item);
    app
}

#[test]
fn layout_buttons_over_eight_render_and_invoke_module_handler() {
    let module = r#"
        Процедура КомандаДействие10(Команда)
            Наименование = "Десятая кнопка";
        КонецПроцедуры
    "#;
    let mut elements: Vec<remove_1c::meta::form_layout::FormLayoutElement> = (1..=10)
        .map(|i| layout_button_item(&format!("КомандаДействие{}", i), None))
        .collect();
    elements.push(layout_button_item("Записать", None));
    let mut app = app_with_configured_item(module, elements);

    // The generic form uses the configured form's elements, commands and
    // layout geometry (not only the hard-coded defaults).
    {
        let item = app.session.item.as_ref().unwrap();
        assert_eq!(item.model.title, "ФормаЭлемента");
        assert_eq!(item.model.commands.len(), 11);
        assert_eq!(
            item.model.commands.iter().filter(|c| c.action == "write").count(),
            1
        );
        assert_eq!(item.model.elements.len(), 11);
        assert!(!item.model.layout_geometry.is_empty());
        assert_eq!(
            item.model.command_handler("КомандаДействие10"),
            Some("КомандаДействие10")
        );
        assert!(app
            .session
            .item
            .as_ref()
            .unwrap()
            .model
            .events
            .is_empty());
    }

    let model = app.session.item.as_ref().unwrap().model.clone();
    let buttons = generic_button_infos(&model);
    assert_eq!(buttons.len(), 11);
    let flow = flow_layout_buttons(&buttons, 12.0, 90.0, 776.0);
    assert_eq!(flow.len(), 11);
    // More than 8 buttons: all laid out, wrapped in rows inside the width.
    let min_y = flow.iter().map(|(r, _)| r.top()).fold(f32::MAX, f32::min);
    let max_y = flow.iter().map(|(r, _)| r.top()).fold(f32::MIN, f32::max);
    assert!(max_y > min_y, "buttons must wrap into multiple rows");
    for (rect, _) in &flow {
        assert!(rect.left() >= 12.0);
        assert!(rect.right() <= 12.0 + 776.0 + 0.01);
        assert!(rect.height() > 0.0 && rect.width() > 0.0);
    }
    let (target_rect, target_button) = flow
        .iter()
        .find(|(_, b)| b.name == "КомандаДействие10")
        .map(|(r, b)| (*r, b.clone()))
        .unwrap();
    assert_eq!(target_button.title, "Действие10");

    // Draw the generic item frame with >8 layout buttons and click the 10th:
    // the real painter path lays it out and invokes the module handler.
    let ctx = egui::Context::default();
    let click_pos = target_rect.center();
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_generic_item(
                &p,
                egui::pos2(0.0, -CONTENT_Y),
                800.0,
                Some(click_pos),
                true,
                1.0,
            );
        },
    );
    let item = app.session.item.as_ref().unwrap();
    assert_eq!(
        item.fields.get("Наименование"),
        Some(&Value::String("Десятая кнопка".into()))
    );
    let toast = app.toast_lines.as_ref().expect("success toast");
    assert_eq!(toast.0, "Команда выполнена");
    assert_eq!(toast.1, "Действие10");

    // Standard layout button «Записать» goes through built-in write.
    let write_flow = flow_layout_buttons(
        &generic_button_infos(&app.session.item.as_ref().unwrap().model),
        12.0,
        90.0,
        776.0,
    );
    let write_rect = write_flow
        .iter()
        .find(|(_, b)| b.name == "Записать")
        .map(|(r, _)| *r)
        .unwrap();
    app.session.item.as_mut().unwrap().fields.insert(
        "Наименование".into(),
        Value::String("Записанный товар".into()),
    );
    app.session.item.as_mut().unwrap().dirty = true;
    assert!(app.invoke_item_command("Записать", "Записать", "write", 2.0));
    assert_eq!(app.session.db.catalog_items("Номенклатура").len(), 1);
    assert!(write_rect.width() > 0.0);
}

#[test]
fn layout_group_panel_renders_child_buttons_and_surfaces_module_errors() {
    let module = r#"
        Процедура КомандаОк(Команда)
            Наименование = "Готово";
        КонецПроцедуры
        Процедура КомандаСбой(Команда)
            ВызватьИсключение "сбой кнопки";
        КонецПроцедуры
    "#;
    let mut elements = vec![remove_1c::meta::form_layout::FormLayoutElement {
        tag: 22,
        name: "ГруппаКоманд".into(),
        ..Default::default()
    }];
    elements.push(layout_button_item("КомандаОк", Some(0)));
    elements.push(layout_button_item("КомандаСбой", Some(0)));
    for i in 1..=8 {
        elements.push(layout_button_item(&format!("КомандаПечать{}", i), Some(0)));
    }
    let mut app = app_with_configured_item(module, elements);
    {
        let model = &app.session.item.as_ref().unwrap().model;
        assert_eq!(model.groups.len(), 1);
        assert_eq!(model.groups[0].children.len(), 10);
        assert_eq!(model.elements.len(), 0);
    }
    let model = app.session.item.as_ref().unwrap().model.clone();
    let infos = generic_button_infos(&model);
    assert_eq!(infos.len(), 10);
    let info_map: BTreeMap<String, (String, String)> = infos
        .iter()
        .map(|b| (b.name.to_lowercase(), (b.title.clone(), b.action.clone())))
        .collect();
    let panel = layout_group_panel(&model.groups[0], &info_map, 8.0, 100.0, 500.0);
    assert_eq!(panel.buttons.len(), 10);
    for (rect, ..) in &panel.buttons {
        assert!(rect.left() >= panel.rect.left());
        assert!(rect.right() <= panel.rect.right() + 0.01);
        assert!(rect.top() >= panel.rect.top());
        assert!(rect.bottom() <= panel.rect.bottom() + 0.01);
    }
    assert!(panel.rect.height() > 40.0, "panel grows with child rows");

    assert!(app.invoke_item_command("КомандаОк", "Ок", "ок", 3.0));
    assert_eq!(
        app.session.item.as_ref().unwrap().fields.get("Наименование"),
        Some(&Value::String("Готово".into()))
    );
    app.toast_lines = None;
    assert!(app.invoke_item_command("КомандаСбой", "Сбой", "сбой", 4.0));
    let toast = app.toast_lines.as_ref().expect("module error toast");
    assert_eq!(toast.0, "Ошибка");
    assert!(toast.1.contains("сбой кнопки"), "{}", toast.1);

    // A form module that fails to parse is surfaced when its command is used.
    let bad_layout = remove_1c::meta::form_layout::FormLayout {
        elements: vec![layout_button_item("КомандаОшибка", None)],
        module: "Процедура Сломанный(".into(),
        ..Default::default()
    };
    let meta = remove_1c::meta::FormMeta {
        name: "ПлохаяФорма".into(),
        kind: FormKind::Item,
        module: "Процедура Сломанный(".into(),
        layout: Some(bad_layout),
    };
    if let Some(obj) = app
        .session
        .db
        .config
        .objects
        .iter_mut()
        .find(|o| o.name == "Номенклатура")
    {
        obj.forms.retain(|f| f.kind != FormKind::Item);
        obj.forms.push(meta);
    }
    let item = ItemForm::new_catalog(&app.session.db, "Номенклатура").unwrap();
    assert!(item.model.module_error.is_some());
    app.session.item = Some(item);
    app.toast_lines = None;
    assert!(app.invoke_item_command("КомандаОшибка", "Ошибка", "ошибка", 5.0));
    let toast = app.toast_lines.as_ref().expect("parse error toast");
    assert_eq!(toast.0, "Ошибка");
    assert!(toast.1.contains("Ошибка модуля формы"), "{}", toast.1);
}

#[test]
fn layout_group_panel_renders_fields_checkbox_table_and_toggles_checkbox() {
    use remove_1c::meta::form_layout::FormLayoutElementKind as K;
    let el = |tag: i64,
              name: &str,
              parent: Option<usize>,
              kind: K,
              title: Option<&str>,
              path: Option<&str>| {
        remove_1c::meta::form_layout::FormLayoutElement {
            tag,
            name: name.into(),
            parent,
            kind,
            title: title.map(str::to_string),
            data_path: path.map(str::to_string),
            ..Default::default()
        }
    };
    let elements = vec![
        el(22, "ГруппаДанные", None, K::Group, Some("Данные"), None),
        el(
            37,
            "Наименование",
            Some(0),
            K::Field,
            Some("Наименование"),
            Some("Наименование"),
        ),
        el(37, "Флаг", Some(0), K::CheckBox, Some("Флаг"), Some("Флаг")),
        el(55, "Товары", Some(0), K::Table, Some("Товары"), Some("Товары")),
        el(
            37,
            "ТоварыНоменклатура",
            Some(3),
            K::Field,
            Some("Номенклатура"),
            Some("Товары.Номенклатура"),
        ),
        layout_button_item("КомандаПроверка", Some(0)),
    ];
    let mut app = app_with_configured_item("", elements);
    let model = app.session.item.as_ref().unwrap().model.clone();
    assert_eq!(model.groups.len(), 1);
    assert_eq!(model.groups[0].children.len(), 4);
    let info_map: BTreeMap<String, (String, String)> = BTreeMap::new();
    let panel = layout_group_panel(&model.groups[0], &info_map, 8.0, 90.0, 784.0);
    assert_eq!(panel.fields.len(), 2);
    assert_eq!(panel.tables.len(), 1);
    assert_eq!(panel.tables[0].columns.len(), 1);
    assert_eq!(panel.tables[0].columns[0].1, "Номенклатура");
    assert!(panel.fields[0].rect.width() > 0.0 && panel.fields[1].rect.width() > 0.0);
    assert_eq!(panel.buttons.len(), 1);

    // Painting with only the checkbox field present (no top-level layout
    // fields) puts the group at y=90; click its checkbox to toggle the value.
    {
        let item = app.session.item.as_mut().unwrap();
        item.fields.clear();
        item.fields
            .insert("Флаг".into(), Value::Bool(false));
        item.tables.clear();
    }
    let model = app.session.item.as_ref().unwrap().model.clone();
    let panel_at = layout_group_panel(&model.groups[0], &info_map, 8.0, 90.0, 784.0);
    let checkbox = panel_at
        .fields
        .iter()
        .find(|f| f.checkbox)
        .expect("checkbox field");
    let click_pos = checkbox.rect.center();
    let ctx = egui::Context::default();
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_generic_item(
                &p,
                egui::pos2(0.0, -CONTENT_Y),
                800.0,
                Some(click_pos),
                true,
                1.0,
            );
        },
    );
    assert_eq!(
        app.session
            .item
            .as_ref()
            .unwrap()
            .fields
            .get("Флаг"),
        Some(&Value::Bool(true))
    );
}

#[test]
fn list_layout_commands_appear_and_dispatch_in_enterprise() {
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::new();
    let module = r#"
        Процедура КомандаСбой(Команда)
            ВызватьИсключение "сбой списка";
        КонецПроцедуры
    "#;
    let layout = remove_1c::meta::form_layout::FormLayout {
        elements: vec![
            layout_button_item("Создать", None),
            layout_button_item("КомандаСбой", None),
        ],
        module: module.to_string(),
        ..Default::default()
    };
    if let Some(obj) = app
        .session
        .db
        .config
        .objects
        .iter_mut()
        .find(|o| o.name == "Номенклатура")
    {
        obj.forms.retain(|f| f.kind != FormKind::List);
        obj.forms.push(remove_1c::meta::FormMeta {
            name: "ФормаСписка".into(),
            kind: FormKind::List,
            module: module.to_string(),
            layout: Some(layout),
        });
    }
    app.session.list = Some(remove_1c::forms::ListForm::open(&app.session.db, "Номенклатура").unwrap());
    let buttons = app.list_layout_buttons();
    assert_eq!(buttons.len(), 2);
    assert_eq!(buttons[0].title, "Создать");
    assert_eq!(buttons[0].action, "create");
    assert_eq!(buttons[1].action, "сбой");

    app.toast_lines = None;
    assert!(app.invoke_list_layout_command(
        &buttons[1].name,
        &buttons[1].title,
        &buttons[1].action,
        1.0
    ));
    let toast = app.toast_lines.as_ref().expect("list module error toast");
    assert_eq!(toast.0, "Ошибка");
    assert!(toast.1.contains("сбой списка"), "{}", toast.1);
}

#[test]
fn report_processor_page_exposes_forms_module_and_runnable_procedure() {
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::new();
    let module = r#"
        Процедура ВыполнитьОтчет()
            Сообщить("Отчёт выполнен");
        КонецПроцедуры
    "#;
    let layout = remove_1c::meta::form_layout::FormLayout {
        elements: vec![layout_button_item("КомандаСформировать", None)],
        module: String::new(),
        ..Default::default()
    };
    let mut obj = test_meta_object("МойОтчет", "Мой отчёт", ObjectKind::Report);
    obj.module = module.to_string();
    obj.forms.push(remove_1c::meta::FormMeta {
        name: "ФормаОтчета".into(),
        kind: FormKind::Item,
        module: String::new(),
        layout: Some(layout),
    });
    app.session.db.config.objects.push(obj);
    let obj_module = app
        .session
        .db
        .config
        .object("МойОтчет")
        .unwrap()
        .module
        .clone();
    let infos = ent_form_infos(app.session.db.config.object("МойОтчет").unwrap());
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].name, "ФормаОтчета");
    assert_eq!(infos[0].elements, 1);
    assert_eq!(infos[0].commands, 1);
    assert_eq!(infos[0].command_names, vec!["КомандаСформировать"]);
    assert_eq!(
        ent_first_no_arg_procedure(&obj_module).as_deref(),
        Some("ВыполнитьОтчет")
    );
    assert_eq!(ent_module_procedures(&obj_module), vec!["ВыполнитьОтчет"]);
    let out = ent_run_page_procedure(&mut app.session.db, &obj_module, "ВыполнитьОтчет")
        .expect("run report procedure");
    assert!(out.contains("Отчёт выполнен"), "{}", out);
    let page = EntObjectPage {
        name: "МойОтчет".into(),
        title: "Мой отчёт".into(),
        kind: EntItemKind::Report,
        section_title: "Отчёты".into(),
        selected_form: Some("ФормаОтчета".into()),
    };
    assert_eq!(page.selected_form.as_deref(), Some("ФормаОтчета"));
    // Painting the report page with a selected form preview must not panic.
    app.enterprise_shell = Some(EntShell {
        sections: Vec::new(),
        users: vec!["Администратор".into()],
        user: Some("Администратор".into()),
        login_sel: 0,
        login_error: None,
        active: 0,
        scroll: 0.0,
        page: Some(page),
        search_open: false,
        search_query: String::new(),
        search_sel: 0,
        search_focus: false,
        favorites: Vec::new(),
        history: Vec::new(),
        top_panel: EntTopPanel::None,
        report_form: None,
    });
    let ctx = egui::Context::default();
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_enterprise_shell(&p, rect, ctx, None, false, false, 1.0);
        },
    );
    assert!(app.enterprise_shell.as_ref().unwrap().page.is_some());
}

// ---------------------------------------------------------------------------
// Report / data-processor managed forms (runtime + enterprise form window)
// ---------------------------------------------------------------------------

fn rf_test_app() -> App {
    use remove_1c::meta::form_layout::{
        FormLayout, FormLayoutAttribute, FormLayoutElement, FormLayoutElementKind,
    };
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::new();
    let module = r#"
    Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
        Заголовок = "Отчёт сформирован";
        Сообщить("Форма создана");
    КонецПроцедуры

    Процедура КомандаСформировать(Команда)
        Таблица = Новый ТаблицаЗначений;
        Таблица.Колонки.Добавить("Товар");
        Таблица.Колонки.Добавить("Сумма");
        Стр = Таблица.Добавить();
        Стр.Товар = "Яблоки";
        Стр.Сумма = 120;
        ЗначениеВРеквизитФормы(Таблица, "Результат");
        Сообщить("Строк: " + Таблица.Количество());
    КонецПроцедуры

    Процедура КомандаСбой(Команда)
        ВызватьИсключение "сбой отчёта";
    КонецПроцедуры

    Процедура ОбновитьДанные()
        Сообщить("Процедура выполнена");
    КонецПроцедуры
    "#;
    let layout = FormLayout {
        title: Some("Отчёт по продажам".into()),
        attributes: vec![
            FormLayoutAttribute {
                id: 0,
                name: "Заголовок".into(),
                title: Some("Заголовок".into()),
                ty_hint: Some("String".into()),
                main: false,
                columns: Vec::new(),
            },
            FormLayoutAttribute {
                id: 0,
                name: "Результат".into(),
                title: Some("Результат".into()),
                ty_hint: Some("ValueTable".into()),
                main: false,
                columns: Vec::new(),
            },
        ],
        elements: vec![
            FormLayoutElement {
                tag: 35,
                name: "Заголовок".into(),
                kind: FormLayoutElementKind::Field,
                title: Some("Заголовок".into()),
                data_path: Some("Заголовок".into()),
                ..Default::default()
            },
            layout_button_item("КомандаСформировать", None),
            layout_button_item("КомандаСбой", None),
        ],
        module: String::new(),
        ..Default::default()
    };
    let mut obj = test_meta_object("ОтчетПродаж", "Отчёт по продажам", ObjectKind::Report);
    obj.forms.push(remove_1c::meta::FormMeta {
        name: "ФормаОтчета".into(),
        kind: FormKind::Item,
        module: module.to_string(),
        layout: Some(layout),
    });
    app.session.db.config.objects.push(obj);
    app
}

fn rf_shell_with_page(app: &mut App, page: EntObjectPage) {
    app.enterprise_shell = Some(EntShell {
        sections: Vec::new(),
        users: vec!["Администратор".into()],
        user: Some("Администратор".into()),
        login_sel: 0,
        login_error: None,
        active: 1,
        scroll: 0.0,
        page: Some(page),
        search_open: false,
        search_query: String::new(),
        search_sel: 0,
        search_focus: false,
        favorites: Vec::new(),
        history: Vec::new(),
        top_panel: EntTopPanel::None,
        report_form: None,
    });
}

fn rf_page() -> EntObjectPage {
    EntObjectPage {
        name: "ОтчетПродаж".into(),
        title: "Отчёт по продажам".into(),
        kind: EntItemKind::Report,
        section_title: "Отчёты".into(),
        selected_form: None,
    }
}

/// First «Открыть форму» button of a report/data-processor page (no modules
/// above the forms list): x = body right - 118 .. body right, y computed from
/// body top + info card/module/forms headers.
fn rf_open_form_button_center() -> egui::Pos2 {
    egui::pos2(1113.0, 374.0)
}

#[test]
fn report_page_open_form_button_opens_runtime_form_and_runs_commands() {
    let mut app = rf_test_app();
    rf_shell_with_page(&mut app, rf_page());
    let ctx = egui::Context::default();
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
    let pos = rf_open_form_button_center();
    // Clicking «Открыть форму» on the page constructs the form runtime and
    // runs ПриСозданииНаСервере.
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_enterprise_shell(&p, rect, ctx, Some(pos), true, false, 1.0);
        },
    );
    {
        let shell = app.enterprise_shell.as_ref().unwrap();
        assert_eq!(
            shell.page.as_ref().and_then(|p| p.selected_form.as_deref()),
            Some("ФормаОтчета")
        );
        let form = shell.report_form.as_ref().expect("runtime form open");
        assert_eq!(form.object, "ОтчетПродаж");
        assert_eq!(form.form_name.as_deref(), Some("ФормаОтчета"));
        assert!(form.open_error.is_none(), "{:?}", form.open_error);
        assert_eq!(
            form.get("Заголовок"),
            Some(&Value::String("Отчёт сформирован".into()))
        );
        assert!(form.messages.iter().any(|m| m.contains("Форма создана")));
        assert_eq!(
            form.executable_commands()
                .iter()
                .map(|c| c.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Сформировать", "Сбой"]
        );
    }

    // The command button action produces a value-table result and message.
    assert!(app.ent_report_form_command("сформировать"));
    {
        let form = app
            .enterprise_shell
            .as_ref()
            .unwrap()
            .report_form
            .as_ref()
            .unwrap();
        assert!(form.last_error.is_none(), "{:?}", form.last_error);
        let table = form.result_table.as_ref().expect("table result");
        assert_eq!(table.columns, vec!["Товар", "Сумма"]);
        assert_eq!(table.rows.len(), 1);
        assert_eq!(table.rows[0][0], "Яблоки");
        assert!(form.messages.iter().any(|m| m.contains("Строк: 1")));
        assert!(form.table("Результат").is_some());
    }

    // A failing command keeps its error on the form (shown in the window).
    assert!(!app.ent_report_form_command("сбой"));
    {
        let form = app
            .enterprise_shell
            .as_ref()
            .unwrap()
            .report_form
            .as_ref()
            .unwrap();
        let err = form.last_error.clone().expect("command error");
        assert!(err.contains("сбой отчёта"), "{}", err);
        assert!(form.messages.iter().any(|m| m.contains("сбой отчёта")));
    }

    // A module procedure button runs the procedure directly.
    assert!(app.ent_report_form_run_procedure("ОбновитьДанные"));
    {
        let form = app
            .enterprise_shell
            .as_ref()
            .unwrap()
            .report_form
            .as_ref()
            .unwrap();
        assert!(form
            .messages
            .iter()
            .any(|m| m.contains("Процедура выполнена")));
    }

    // Run the report command again and open the existing preview/export
    // window with its result table.
    assert!(app.ent_report_form_command("КомандаСформировать"));
    assert!(app.ent_report_form_preview());
    let (title, table) = report_ui::current().expect("report preview open");
    assert!(title.contains("Отчёт по продажам"), "{}", title);
    assert_eq!(table.rows[0][0], "Яблоки");
    report_ui::close();

    // Painting the form window (with commands, procedures, messages, result,
    // attributes and elements) must not panic and keeps the form open.
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_enterprise_shell(&p, rect, ctx, None, false, false, 2.0);
        },
    );
    assert!(app
        .enterprise_shell
        .as_ref()
        .unwrap()
        .report_form
        .is_some());

    // Closing the form clears both the window and the selected-form preview.
    app.ent_close_report_form();
    let shell = app.enterprise_shell.as_ref().unwrap();
    assert!(shell.report_form.is_none());
    assert!(shell.page.as_ref().and_then(|p| p.selected_form.as_ref()).is_none());
}

#[test]
fn report_page_default_form_opens_with_object_attributes_and_module() {
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::new();
    let mut obj = test_meta_object("МойОтчет", "Мой отчёт", ObjectKind::Report);
    obj.attributes.push(remove_1c::meta::Attribute {
        name: "Организация".into(),
        synonym: "Организация".into(),
        ty: TypeDef::String { length: 100 },
        required: false,
        role: remove_1c::meta::AttributeRole::Attribute,
    });
    obj.module = r#"
    Процедура ВыполнитьОтчет()
        Сообщить("Отчёт выполнен");
    КонецПроцедуры
    "#
    .into();
    app.session.db.config.objects.push(obj);
    rf_shell_with_page(
        &mut app,
        EntObjectPage {
            name: "МойОтчет".into(),
            title: "Мой отчёт".into(),
            kind: EntItemKind::Report,
            section_title: "Отчёты".into(),
            selected_form: None,
        },
    );
    let ctx = egui::Context::default();
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
    let pos = rf_open_form_button_center();
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_enterprise_shell(&p, rect, ctx, Some(pos), true, false, 1.0);
        },
    );
    {
        let shell = app.enterprise_shell.as_ref().unwrap();
        let form = shell.report_form.as_ref().expect("default form open");
        assert!(form.default_form);
        assert!(form.form_name.is_none());
        assert!(form.model.attribute("Организация").is_some());
        assert!(form.model.find_element_named("Организация").is_some());
        assert_eq!(
            form.get("Организация"),
            Some(&Value::String(String::new()))
        );
        assert!(form
            .executable_commands()
            .iter()
            .any(|c| c.name == "ВыполнитьОтчет"));
    }
    assert!(app.ent_report_form_command("выполнитьотчет"));
    let form = app
        .enterprise_shell
        .as_ref()
        .unwrap()
        .report_form
        .as_ref()
        .unwrap();
    assert!(form.messages.iter().any(|m| m.contains("Отчёт выполнен")));
    // No table result -> preview button/action is unavailable.
    assert!(!app.ent_report_form_preview());
}

// ---------------------------------------------------------------------------
// Interactive group tables, change handlers and Ctrl+P print preview
// ---------------------------------------------------------------------------

fn group_layout_el(
    kind: remove_1c::meta::form_layout::FormLayoutElementKind,
    tag: i64,
    name: &str,
    parent: Option<usize>,
    title: Option<&str>,
    data_path: Option<&str>,
) -> remove_1c::meta::form_layout::FormLayoutElement {
    remove_1c::meta::form_layout::FormLayoutElement {
        tag,
        name: name.into(),
        parent,
        kind,
        title: title.map(str::to_string),
        data_path: data_path.map(str::to_string),
        ..Default::default()
    }
}

fn app_with_doc_layout(
    module: &str,
    elements: Vec<remove_1c::meta::form_layout::FormLayoutElement>,
) -> App {
    let mut app = demo_app_with_list("Заказы");
    let layout = remove_1c::meta::form_layout::FormLayout {
        elements,
        module: module.to_string(),
        ..Default::default()
    };
    let meta = remove_1c::meta::FormMeta {
        name: "ФормаДокумента".into(),
        kind: FormKind::Item,
        module: module.to_string(),
        layout: Some(layout),
    };
    if let Some(obj) = app
        .session
        .db
        .config
        .objects
        .iter_mut()
        .find(|o| o.name == "Заказы")
    {
        obj.forms.retain(|f| f.kind != FormKind::Item);
        obj.forms.push(meta);
    }
    app.activate_menu_item(MAct::EditDoc, 1.0);
    assert!(app.session.item.is_some(), "document item must be open");
    app
}

fn grouped_table_elements() -> Vec<remove_1c::meta::form_layout::FormLayoutElement> {
    use remove_1c::meta::form_layout::FormLayoutElementKind as K;
    vec![
        group_layout_el(K::Group, 22, "ГруппаТовары", None, Some("Товары"), None),
        group_layout_el(
            K::Table,
            55,
            "ТаблицаТовары",
            Some(0),
            Some("Товары"),
            Some("Товары"),
        ),
        group_layout_el(
            K::Field,
            37,
            "ТоварыНоменклатура",
            Some(1),
            Some("Номенклатура"),
            Some("Товары.Номенклатура"),
        ),
        group_layout_el(
            K::Field,
            37,
            "ТоварыЦена",
            Some(1),
            Some("Цена"),
            Some("Товары.Цена"),
        ),
    ]
}

/// Geometry of the group table in `draw_generic_item` for a document form
/// with a single layout group (no top-level layout fields or buttons):
/// toolbar content (90) + Номер/Дата (66) + top-level «Товары» section
/// (label/add 32 + header 24 + 24 per row) + group header/title spacing (50).
fn doc_group_table_rect(app: &App) -> egui::Rect {
    let item = app.session.item.as_ref().expect("item");
    let rows = item.table_rows("Товары").len();
    let group_top = 90.0 + 66.0 + 8.0 + 24.0 + 24.0 + rows as f32 * 24.0;
    let infos = generic_button_infos(&item.model);
    let info_map: BTreeMap<String, (String, String)> = infos
        .iter()
        .map(|b| (b.name.to_lowercase(), (b.title.clone(), b.action.clone())))
        .collect();
    let panel = layout_group_panel(&item.model.groups[0], &info_map, 8.0, group_top, 784.0);
    panel.tables[0].rect
}

fn item_key_event(key: egui::Key, ctrl: bool) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers {
            ctrl,
            command: ctrl,
            ..Default::default()
        },
    }
}

fn draw_item_pass_with_event(
    app: &mut App,
    pointer: Option<egui::Pos2>,
    clicked: bool,
    events: Vec<egui::Event>,
    now: f64,
) {
    let ctx = egui::Context::default();
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            events,
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_generic_item(&p, egui::pos2(0.0, -CONTENT_Y), 800.0, pointer, clicked, now);
            app.handle_keys(ctx, now);
        },
    );
}

#[test]
fn grouped_table_edit_add_delete_and_rights_via_gui() {
    let module = r#"
        Процедура ТоварыПриИзмененииСтроки(Элемент)
            Комментарий = "Строка изменена";
        КонецПроцедуры
    "#;
    let mut app = app_with_doc_layout(module, grouped_table_elements());
    {
        let item = app.session.item.as_mut().unwrap();
        item.tables.get_mut("Товары").unwrap().clear();
        item.fields
            .insert("Комментарий".into(), Value::String(String::new()));
    }
    app.session.item_add_row("Товары").unwrap();
    app.session.item_add_row("Товары").unwrap();
    app.session
        .item_set_cell("Товары", 0, "Номенклатура", Value::String("Гвозди".into()))
        .unwrap();
    app.session
        .item_set_cell("Товары", 0, "Цена", Value::Number(10.0))
        .unwrap();
    app.session
        .item_set_cell("Товары", 1, "Номенклатура", Value::String("Шурупы".into()))
        .unwrap();

    // Click the first row's «Номенклатура» cell inside the group table.
    let table = doc_group_table_rect(&app);
    let cell_click = egui::pos2(table.left() + 50.0, table.top() + 22.0 + 11.0);
    draw_item_pass_with_event(&mut app, Some(cell_click), true, vec![], 1.0);
    assert_eq!(app.field_focus, 3);
    assert_eq!(
        app.generic_field.as_deref(),
        Some("table:Товары:0:Номенклатура")
    );
    assert_eq!(app.field_buf, "Гвозди");

    // Enter commits the edit and runs the row-change handler.
    app.field_buf = "Молотки".into();
    draw_item_pass_with_event(&mut app, None, false, vec![item_key_event(egui::Key::Enter, false)], 2.0);
    assert_eq!(app.field_focus, 0);
    {
        let item = app.session.item.as_ref().unwrap();
        assert_eq!(
            item.table_rows("Товары")[0].get("Номенклатура"),
            Some(&Value::String("Молотки".into()))
        );
        assert_eq!(
            item.fields.get("Комментарий"),
            Some(&Value::String("Строка изменена".into())),
            "row change handler must run after cell edit"
        );
    }

    // Footer «Добавить» adds a row to the same section.
    let table = doc_group_table_rect(&app);
    let add_click = egui::pos2(table.left() + 6.0 + 41.0, table.bottom() - 24.0 + 1.0 + 10.0);
    draw_item_pass_with_event(&mut app, Some(add_click), true, vec![], 3.0);
    assert_eq!(app.session.item.as_ref().unwrap().table_rows("Товары").len(), 3);

    // Row «×» deletes that row.
    let table = doc_group_table_rect(&app);
    let del_click = egui::pos2(table.right() - 24.0 + 10.0, table.top() + 22.0 + 1.0 + 10.0);
    draw_item_pass_with_event(&mut app, Some(del_click), true, vec![], 4.0);
    assert_eq!(app.session.item.as_ref().unwrap().table_rows("Товары").len(), 2);

    // Without rights («Гость» has no roles) adding and deleting are refused
    // and the data stays unchanged.
    use remove_1c::meta::rights::User;
    app.session
        .db
        .rights_mut()
        .add_user(User::new("Гость"))
        .unwrap();
    app.session.login("Гость").unwrap();
    app.toast_lines = None;
    let table = doc_group_table_rect(&app);
    let add_click = egui::pos2(table.left() + 6.0 + 41.0, table.bottom() - 24.0 + 1.0 + 10.0);
    draw_item_pass_with_event(&mut app, Some(add_click), true, vec![], 5.0);
    assert_eq!(app.session.item.as_ref().unwrap().table_rows("Товары").len(), 2);
    assert!(
        app.toast_lines
            .as_ref()
            .map(|t| t.1.contains("Нет прав"))
            .unwrap_or(false),
        "rights refusal toast expected: {:?}",
        app.toast_lines
    );
    app.toast_lines = None;
    let table = doc_group_table_rect(&app);
    let del_click = egui::pos2(table.right() - 24.0 + 10.0, table.top() + 22.0 + 1.0 + 10.0);
    draw_item_pass_with_event(&mut app, Some(del_click), true, vec![], 6.0);
    assert_eq!(app.session.item.as_ref().unwrap().table_rows("Товары").len(), 2);
    assert!(
        app.toast_lines
            .as_ref()
            .map(|t| t.1.contains("Нет прав"))
            .unwrap_or(false),
        "rights refusal toast expected: {:?}",
        app.toast_lines
    );
}

#[test]
fn grouped_table_scroll_window_and_wheel() {
    let mut app = app_with_doc_layout("", grouped_table_elements());
    {
        let item = app.session.item.as_mut().unwrap();
        item.tables.get_mut("Товары").unwrap().clear();
    }
    for i in 0..12 {
        let row = app.session.item_add_row("Товары").unwrap();
        app.session
            .item_set_cell(
                "Товары",
                row,
                "Номенклатура",
                Value::String(format!("Строка {}", i)),
            )
            .unwrap();
    }

    // With a scroll offset of 1 the first visible slot shows row 1.
    app.group_table_scroll.insert("товары".into(), 1);
    let table = doc_group_table_rect(&app);
    let click = egui::pos2(table.left() + 50.0, table.top() + 22.0 + 11.0);
    draw_item_pass_with_event(&mut app, Some(click), true, vec![], 1.0);
    assert_eq!(
        app.generic_field.as_deref(),
        Some("table:Товары:1:Номенклатура"),
        "visible window must start at the stored scroll offset"
    );
    assert_eq!(app.field_buf, "Строка 1");

    // Wheel down inside the table advances the stored offset.
    app.field_focus = 0;
    let before = app.group_table_scroll.get("товары").copied().unwrap_or(0);
    let table = doc_group_table_rect(&app);
    let hover = table.center();
    let wheel = egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -40.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: egui::Modifiers::default(),
    };
    let ctx = egui::Context::default();
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            events: vec![wheel],
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_generic_item(&p, egui::pos2(0.0, -CONTENT_Y), 800.0, Some(hover), false, 2.0);
        },
    );
    let after = app.group_table_scroll.get("товары").copied().unwrap_or(0);
    assert!(
        after > before,
        "wheel down over the table must advance scroll ({} -> {})",
        before,
        after
    );
}

#[test]
fn grouped_checkbox_and_field_change_handlers_run() {
    use remove_1c::meta::form_layout::FormLayoutElementKind as K;
    let module = r#"
        Процедура ФлагПриИзменении(Элемент)
            Наименование = "Флаг изменён";
        КонецПроцедуры
        Процедура НаименованиеПриИзменении(Элемент)
            Цена = 99;
        КонецПроцедуры
    "#;
    let elements = vec![
        group_layout_el(K::Group, 22, "Группа", None, Some("Данные"), None),
        group_layout_el(K::CheckBox, 37, "Флаг", Some(0), Some("Флаг"), Some("Флаг")),
        group_layout_el(
            K::Field,
            37,
            "Наименование",
            Some(0),
            Some("Наименование"),
            Some("Наименование"),
        ),
    ];
    let mut app = app_with_configured_item(module, elements);
    {
        let item = app.session.item.as_mut().unwrap();
        item.fields.clear();
        item.fields.insert("Флаг".into(), Value::Bool(false));
        item.fields
            .insert("Наименование".into(), Value::String("Старое".into()));
        item.fields.insert("Цена".into(), Value::Number(1.0));
    }
    let model = app.session.item.as_ref().unwrap().model.clone();
    let infos = generic_button_infos(&model);
    let info_map: BTreeMap<String, (String, String)> = infos
        .iter()
        .map(|b| (b.name.to_lowercase(), (b.title.clone(), b.action.clone())))
        .collect();
    let panel = layout_group_panel(&model.groups[0], &info_map, 8.0, 90.0, 784.0);

    // Click the checkbox: it toggles and «ФлагПриИзменении» sets Наименование.
    let checkbox = panel
        .fields
        .iter()
        .find(|f| f.checkbox)
        .expect("checkbox")
        .rect
        .center();
    draw_item_pass_with_event(&mut app, Some(checkbox), true, vec![], 1.0);
    {
        let item = app.session.item.as_ref().unwrap();
        assert_eq!(item.fields.get("Флаг"), Some(&Value::Bool(true)));
        assert_eq!(
            item.fields.get("Наименование"),
            Some(&Value::String("Флаг изменён".into()))
        );
    }

    // Click the field, type a new value and commit with Enter: the
    // «НаименованиеПриИзменении» handler sets Цена = 99.
    let field = panel
        .fields
        .iter()
        .find(|f| !f.checkbox && f.name == "Наименование")
        .expect("name field")
        .rect
        .center();
    draw_item_pass_with_event(&mut app, Some(field), true, vec![], 2.0);
    assert_eq!(app.field_focus, 3);
    assert_eq!(app.generic_field.as_deref(), Some("Наименование"));
    app.field_buf = "Новое".into();
    draw_item_pass_with_event(&mut app, None, false, vec![item_key_event(egui::Key::Enter, false)], 3.0);
    let item = app.session.item.as_ref().unwrap();
    assert_eq!(
        item.fields.get("Наименование"),
        Some(&Value::String("Новое".into()))
    );
    assert_eq!(item.fields.get("Цена"), Some(&Value::Number(99.0)));
}

#[test]
fn form_change_handler_error_is_shown_as_toast() {
    use remove_1c::meta::form_layout::FormLayoutElementKind as K;
    let module = r#"
        Процедура ФлагПриИзменении(Элемент)
            ВызватьИсключение "сбой обработчика";
        КонецПроцедуры
    "#;
    let elements = vec![
        group_layout_el(K::Group, 22, "Группа", None, Some("Данные"), None),
        group_layout_el(K::CheckBox, 37, "Флаг", Some(0), Some("Флаг"), Some("Флаг")),
    ];
    let mut app = app_with_configured_item(module, elements);
    {
        let item = app.session.item.as_mut().unwrap();
        item.fields.clear();
        item.fields.insert("Флаг".into(), Value::Bool(false));
    }
    let model = app.session.item.as_ref().unwrap().model.clone();
    let infos = generic_button_infos(&model);
    let info_map: BTreeMap<String, (String, String)> = infos
        .iter()
        .map(|b| (b.name.to_lowercase(), (b.title.clone(), b.action.clone())))
        .collect();
    let panel = layout_group_panel(&model.groups[0], &info_map, 8.0, 90.0, 784.0);
    let checkbox = panel.fields.iter().find(|f| f.checkbox).unwrap().rect.center();
    draw_item_pass_with_event(&mut app, Some(checkbox), true, vec![], 1.0);
    let item = app.session.item.as_ref().unwrap();
    assert_eq!(item.fields.get("Флаг"), Some(&Value::Bool(true)));
    let toast = app.toast_lines.as_ref().expect("handler error toast");
    assert!(
        toast.1.contains("сбой обработчика") || toast.1.contains("Ошибка обработчика"),
        "{:?}",
        toast
    );
}

#[test]
fn ctrl_p_opens_print_preview_for_list_and_item() {
    // List screen.
    report_ui::close();
    let mut app = demo_app_with_list("Заказы");
    let ctx = egui::Context::default();
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            events: vec![item_key_event(egui::Key::P, true)],
            ..Default::default()
        },
        |ctx| app.handle_keys(ctx, 1.0),
    );
    let (title, table) = report_ui::current().expect("list preview opened by Ctrl+P");
    assert!(title.contains("Заказы"), "{}", title);
    assert!(!table.rows.is_empty());
    report_ui::close();

    // Document item screen (tabular section).
    app.activate_menu_item(MAct::EditDoc, 2.0);
    assert!(app.session.item.is_some());
    let ctx = egui::Context::default();
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            events: vec![item_key_event(egui::Key::P, true)],
            ..Default::default()
        },
        |ctx| app.handle_keys(ctx, 3.0),
    );
    let (title, table) = report_ui::current().expect("item preview opened by Ctrl+P");
    assert!(title.contains("Заказы") && title.contains("Товары"), "{}", title);
    assert!(!table.rows.is_empty());
    report_ui::close();
}

fn app_with_layout_list(
    object: &str,
    form_title: &str,
    columns: &[(&str, &str)],
) -> App {
    use remove_1c::meta::form_layout::{
        FormLayout, FormLayoutAttribute, FormLayoutElement, FormLayoutElementKind as K,
    };
    use remove_1c::meta::{FormKind as MetaFormKind, FormMeta};
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::new();
    app.session.seed_gui_demo();
    let el = |tag: i64,
              name: &str,
              parent: Option<usize>,
              kind: K,
              title: Option<&str>,
              path: Option<&str>| FormLayoutElement {
        tag,
        name: name.into(),
        parent,
        kind,
        title: title.map(str::to_string),
        data_path: path.map(str::to_string),
        ..Default::default()
    };
    let mut elements = vec![el(
        55,
        "Список",
        None,
        K::Table,
        None,
        Some("Список"),
    )];
    for (key, title) in columns {
        elements.push(el(
            37,
            key,
            Some(0),
            K::Field,
            Some(title),
            Some(&format!("Список.{}", key)),
        ));
    }
    let layout = FormLayout {
        title: Some(form_title.into()),
        attributes: vec![FormLayoutAttribute {
            id: 1,
            name: "Список".into(),
            title: None,
            ty_hint: Some("DynamicList".into()),
            main: true,
            columns: Vec::new(),
        }],
        elements,
        ..Default::default()
    };
    let meta = FormMeta {
        name: "ФормаСписка".into(),
        kind: MetaFormKind::List,
        module: String::new(),
        layout: Some(layout),
    };
    if let Some(obj) = app
        .session
        .db
        .config
        .objects
        .iter_mut()
        .find(|o| o.name == object)
    {
        obj.forms.retain(|f| f.kind != MetaFormKind::List);
        obj.forms.push(meta);
    }
    let (ok, detail) = app
        .session
        .apply_op("enterprise.openSection", "", object);
    assert!(ok, "openSection {} failed: {}", object, detail);
    app.doc_sel = 0;
    app.cat_sel = 0;
    app
}

#[test]
fn layout_doc_list_draws_columns_sorts_on_header_click_and_exports_them() {
    report_ui::close();
    let mut app = app_with_layout_list(
        "Заказы",
        "Реестр заказов",
        &[("Номер", "Номер заказа"), ("Дата", "Дата заказа"), ("Проведен", "Проведён")],
    );
    let model = app.session.list.as_ref().unwrap().model.clone();
    assert_eq!(model.title, "Реестр заказов");
    assert_eq!(
        list_columns(&model),
        vec!["Номер заказа", "Дата заказа", "Проведён"]
    );
    let specs = list_column_specs(&model);
    assert_eq!(
        specs.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(),
        vec!["Номер", "Дата", "Проведен"]
    );
    let widths = list_column_widths(&specs, 800.0 - 16.0);
    let date_header_x = widths[0] + widths[1] / 2.0;
    let pos = egui::pos2(date_header_x, 82.0 + 14.0);
    let ctx = egui::Context::default();
    // First click: ascending by Дата (13:19 before 13:28).
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_doc_list(
                &p,
                egui::pos2(0.0, -CONTENT_Y),
                800.0,
                650.0,
                Some(pos),
                true,
                false,
                1.0,
            );
        },
    );
    assert_eq!(
        app.session
            .list
            .as_ref()
            .unwrap()
            .sort_direction("Дата"),
        Some(true)
    );
    let asc = app.session.list.as_ref().unwrap().filtered_rows();
    assert_eq!(asc, vec![0, 1]);

    // Second click: descending.
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_doc_list(
                &p,
                egui::pos2(0.0, -CONTENT_Y),
                800.0,
                650.0,
                Some(pos),
                true,
                false,
                2.0,
            );
        },
    );
    assert_eq!(
        app.session
            .list
            .as_ref()
            .unwrap()
            .sort_direction("Дата"),
        Some(false)
    );
    let desc = app.session.list.as_ref().unwrap().filtered_rows();
    assert_eq!(desc, vec![1, 0]);
    assert_ne!(asc, desc);

    // Third click: unsorted.
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_doc_list(
                &p,
                egui::pos2(0.0, -CONTENT_Y),
                800.0,
                650.0,
                Some(pos),
                true,
                false,
                3.0,
            );
        },
    );
    assert_eq!(
        app.session
            .list
            .as_ref()
            .unwrap()
            .sort_direction("Дата"),
        None
    );
    assert_eq!(
        app.session.list.as_ref().unwrap().filtered_rows(),
        vec![0, 1]
    );

    // Preview / CSV / HTML use layout columns and layout titles.
    let (title, table) = app.current_report_table().expect("doc list report");
    assert_eq!(table.columns, vec!["Номер заказа", "Дата заказа", "Проведён"]);
    assert_eq!(table.row_count(), 2);
    assert!(table.rows.iter().any(|r| r[0] == "00000001" && r[2] == "Да"));
    let dir = std::env::temp_dir().join(format!(
        "remove1c-layout-list-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    report_ui::open_with_dir(title.clone(), table.clone(), dir.clone());
    let csv_path = report_ui::save_current_csv().expect("csv");
    let csv = std::fs::read_to_string(&csv_path).unwrap();
    assert!(csv.starts_with("\u{feff}Номер заказа,Дата заказа,Проведён\r\n"));
    let html_path = report_ui::save_current_html().expect("html");
    let html = std::fs::read_to_string(&html_path).unwrap();
    assert!(html.contains("<th>Номер заказа</th>"));
    assert!(html.contains("<th>Дата заказа</th>"));
    assert!(html.contains("<th>Проведён</th>"));
    report_ui::close();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn layout_catalog_list_sorts_by_layout_column_and_exports_it() {
    let mut app = app_with_layout_list(
        "Номенклатура",
        "Список товаров",
        &[("Наименование", "Товар"), ("Код", "Артикул")],
    );
    let model = app.session.list.as_ref().unwrap().model.clone();
    assert_eq!(list_columns(&model), vec!["Товар", "Артикул"]);
    let specs = list_column_specs(&model);
    let widths = list_column_widths(&specs, 800.0 - 16.0);
    let code_header_x = widths[0] + widths[1] / 2.0;
    let pos = egui::pos2(code_header_x, 82.0 + 14.0);
    let ctx = egui::Context::default();
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_catalog_list(
                &p,
                egui::pos2(0.0, -CONTENT_Y),
                800.0,
                650.0,
                Some(pos),
                true,
                false,
                1.0,
            );
        },
    );
    assert_eq!(
        app.session
            .list
            .as_ref()
            .unwrap()
            .sort_direction("Код"),
        Some(true)
    );
    assert_eq!(
        app.session.list.as_ref().unwrap().filtered_rows(),
        vec![0, 1]
    );
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_catalog_list(
                &p,
                egui::pos2(0.0, -CONTENT_Y),
                800.0,
                650.0,
                Some(pos),
                true,
                false,
                2.0,
            );
        },
    );
    assert_eq!(
        app.session
            .list
            .as_ref()
            .unwrap()
            .sort_direction("Код"),
        Some(false)
    );
    assert_eq!(
        app.session.list.as_ref().unwrap().filtered_rows(),
        vec![1, 0]
    );
    let (_, table) = app.current_report_table().expect("catalog report");
    assert_eq!(table.columns, vec!["Товар", "Артикул"]);
    assert!(table
        .rows
        .iter()
        .any(|r| r[0].contains("Демо-товар") && r[1] == "000000001"));
}

// ---- W20-B: filter/settings panel GUI tests --------------------------------

fn w20_base() -> egui::Pos2 {
    egui::pos2(0.0, -CONTENT_Y)
}

fn w20_screen_input() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(900.0, 700.0),
        )),
        ..Default::default()
    }
}

fn w20_draw_doc(app: &mut App, ctx: &egui::Context, pointer: Option<egui::Pos2>, clicked: bool) {
    let input = w20_screen_input();
    run_pass_clear(ctx, input, |ctx| {
        let p = ctx.layer_painter(egui::LayerId::background());
        app.draw_doc_list(&p, w20_base(), 800.0, 650.0, pointer, clicked, false, 1.0);
    });
}

fn w20_draw_catalog(app: &mut App, ctx: &egui::Context, pointer: Option<egui::Pos2>, clicked: bool) {
    let input = w20_screen_input();
    run_pass_clear(ctx, input, |ctx| {
        let p = ctx.layer_painter(egui::LayerId::background());
        app.draw_catalog_list(&p, w20_base(), 800.0, 650.0, pointer, clicked, false, 1.0);
    });
}

fn w20_draw_register(app: &mut App, ctx: &egui::Context, pointer: Option<egui::Pos2>, clicked: bool) {
    let input = w20_screen_input();
    run_pass_clear(ctx, input, |ctx| {
        let p = ctx.layer_painter(egui::LayerId::background());
        app.draw_register_list(&p, w20_base(), 800.0, 650.0, pointer, clicked, 1.0);
    });
}

fn w20_draw_panel(
    app: &mut App,
    ctx: &egui::Context,
    pointer: Option<egui::Pos2>,
    clicked: bool,
) -> Option<FilterPanelLayout> {
    let input = w20_screen_input();
    run_pass_clear(ctx, input, |ctx| {
        let p = ctx.layer_painter(egui::LayerId::background());
        app.draw_filter_menu(&p, w20_base(), 800.0, pointer, clicked);
    });
    filter_panel_layout()
}

fn w20_filter_btn_center() -> egui::Pos2 {
    egui::pos2(800.0 - 131.0 + 20.5, 52.0 + 13.0)
}

#[test]
fn w20_filter_panel_opens_types_and_applies_boolean_filter() {
    reset_list_view_store();
    report_ui::close();
    let mut app = demo_app_with_list("Заказы");
    let ctx = egui::Context::default();

    // The «Отбор» (▽▾) button opens the panel.
    w20_draw_doc(&mut app, &ctx, Some(w20_filter_btn_center()), true);
    assert!(app.doc_filter_menu, "filter button opens the panel");

    let cols = app.session.list.as_ref().unwrap().all_columns();
    let field_idx = cols
        .iter()
        .position(|c| c.key.eq_ignore_ascii_case("Проведен"))
        .expect("document list has Проведен column");
    set_filter_panel_draft(field_idx, 0, "");
    let layout = w20_draw_panel(&mut app, &ctx, None, false).expect("panel layout");
    assert!(layout.rect.width() >= 360.0);
    assert!(layout.rect.contains(layout.add.center()));

    // Click the value field and type «Да» through the real key handler.
    w20_draw_panel(&mut app, &ctx, Some(layout.value.center()), true);
    assert!(filter_panel_state().value_focus);
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![egui::Event::Text("Да".into())],
            ..Default::default()
        },
        |ctx| app.handle_keys(ctx, 2.0),
    );
    assert_eq!(filter_panel_state().value, "Да");

    // Click «Добавить»: filter applies live to the list and is saved.
    w20_draw_panel(&mut app, &ctx, Some(layout.add.center()), true);
    {
        let list = app.session.list.as_ref().unwrap();
        assert_eq!(list.filters().len(), 1);
        assert_eq!(list.filters()[0].value, Value::Bool(true));
        assert_eq!(list.filtered_rows().len(), 1);
        assert!(list.rows[list.filtered_rows()[0]].posted);
    }
    assert!(filter_panel_state().error.is_none());
    let stored = stored_list_settings(&app.current_user_key(), "Заказы").expect("saved");
    assert_eq!(stored.filters.len(), 1);

    // Remove the active filter with its ✕ button.
    let layout = w20_draw_panel(&mut app, &ctx, None, false).expect("panel layout");
    assert_eq!(layout.filter_remove.len(), 1);
    w20_draw_panel(
        &mut app,
        &ctx,
        Some(layout.filter_remove[0].center()),
        true,
    );
    assert!(app.session.list.as_ref().unwrap().filters().is_empty());
    assert_eq!(app.session.list.as_ref().unwrap().filtered_rows().len(), 2);

    // Esc closes the panel.
    let esc = egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: Some(egui::Key::Escape),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![esc],
            ..Default::default()
        },
        |ctx| app.handle_keys(ctx, 3.0),
    );
    assert!(!app.doc_filter_menu);
    assert!(filter_panel_layout().is_some());
}

#[test]
fn w20_filter_panel_parses_numbers_dates_and_validates_input() {
    reset_list_view_store();
    report_ui::close();
    let ctx = egui::Context::default();

    // Catalog list: numeric column (Цена) validation + comma decimal.
    let mut app = demo_app_with_list("Номенклатура");
    for (key, price) in [("000000001", 5.0), ("000000002", 15.0)] {
        if let Some(item) = app.session.db.catalog_item_mut("Номенклатура", key) {
            item.attrs.insert("Цена".into(), Value::Number(price));
        }
    }
    app.reload_current_list();
    w20_draw_catalog(&mut app, &ctx, Some(w20_filter_btn_center()), true);
    assert!(app.doc_filter_menu, "catalog filter button opens panel");
    let cols = app.session.list.as_ref().unwrap().all_columns();
    let price_idx = cols
        .iter()
        .position(|c| c.key.eq_ignore_ascii_case("Цена"))
        .expect("catalog has Цена column");
    let op_more_eq = CompareOp::ALL
        .iter()
        .position(|op| *op == CompareOp::MoreEq)
        .unwrap();

    set_filter_panel_draft(price_idx, op_more_eq, "abc");
    let layout = w20_draw_panel(&mut app, &ctx, None, false).unwrap();
    w20_draw_panel(&mut app, &ctx, Some(layout.add.center()), true);
    assert!(app.session.list.as_ref().unwrap().filters().is_empty());
    assert!(filter_panel_state()
        .error
        .as_deref()
        .unwrap_or("")
        .contains("число"));

    set_filter_panel_draft(price_idx, op_more_eq, "10,0");
    let layout = w20_draw_panel(&mut app, &ctx, None, false).unwrap();
    w20_draw_panel(&mut app, &ctx, Some(layout.add.center()), true);
    {
        let list = app.session.list.as_ref().unwrap();
        assert_eq!(list.filters().len(), 1);
        assert_eq!(list.filters()[0].value, Value::Number(10.0));
        assert_eq!(list.filtered_rows(), vec![1]);
    }
    let layout = w20_draw_panel(&mut app, &ctx, None, false).unwrap();
    w20_draw_panel(&mut app, &ctx, Some(layout.close.center()), true);
    assert!(!app.doc_filter_menu);

    // Document list: date validation + chronological comparison + bool error.
    let mut docs = demo_app_with_list("Заказы");
    w20_draw_doc(&mut docs, &ctx, Some(w20_filter_btn_center()), true);
    let cols = docs.session.list.as_ref().unwrap().all_columns();
    let date_idx = cols
        .iter()
        .position(|c| c.key.eq_ignore_ascii_case("Дата"))
        .expect("document has Дата column");
    let op_less_eq = CompareOp::ALL
        .iter()
        .position(|op| *op == CompareOp::LessEq)
        .unwrap();
    set_filter_panel_draft(date_idx, op_less_eq, "99.99.2026");
    let layout = w20_draw_panel(&mut docs, &ctx, None, false).unwrap();
    w20_draw_panel(&mut docs, &ctx, Some(layout.add.center()), true);
    assert!(docs.session.list.as_ref().unwrap().filters().is_empty());
    assert!(filter_panel_state()
        .error
        .as_deref()
        .unwrap_or("")
        .contains("дата"));

    set_filter_panel_draft(date_idx, op_less_eq, "15.12.2026 13:20:00");
    let layout = w20_draw_panel(&mut docs, &ctx, None, false).unwrap();
    w20_draw_panel(&mut docs, &ctx, Some(layout.add.center()), true);
    {
        let list = docs.session.list.as_ref().unwrap();
        assert_eq!(list.filters().len(), 1);
        assert!(matches!(list.filters()[0].value, Value::Date(_)));
        assert_eq!(list.filtered_rows(), vec![0]); // 13:19:13 <= 13:20:00
    }
    let layout = w20_draw_panel(&mut docs, &ctx, None, false).unwrap();
    w20_draw_panel(&mut docs, &ctx, Some(layout.clear_filters.center()), true);
    assert!(docs.session.list.as_ref().unwrap().filters().is_empty());

    let cols = docs.session.list.as_ref().unwrap().all_columns();
    let posted_idx = cols
        .iter()
        .position(|c| c.key.eq_ignore_ascii_case("Проведен"))
        .unwrap();
    set_filter_panel_draft(posted_idx, 0, "может быть");
    let layout = w20_draw_panel(&mut docs, &ctx, None, false).unwrap();
    w20_draw_panel(&mut docs, &ctx, Some(layout.add.center()), true);
    assert!(docs.session.list.as_ref().unwrap().filters().is_empty());
    assert!(filter_panel_state()
        .error
        .as_deref()
        .unwrap_or("")
        .contains("Да или Нет"));
}

#[test]
fn w20_list_settings_persist_per_user_across_reopen() {
    reset_list_view_store();
    report_ui::close();
    let ctx = egui::Context::default();
    let mut app = demo_app_with_list("Заказы");
    app.session.login("w20_anna").unwrap();
    w20_draw_doc(&mut app, &ctx, None, false);
    assert!(stored_list_settings("w20_anna", "Заказы").is_none());

    // Open panel and add a boolean filter.
    w20_draw_doc(&mut app, &ctx, Some(w20_filter_btn_center()), true);
    assert!(app.doc_filter_menu);
    let cols = app.session.list.as_ref().unwrap().all_columns();
    let posted_idx = cols
        .iter()
        .position(|c| c.key.eq_ignore_ascii_case("Проведен"))
        .unwrap();
    set_filter_panel_draft(posted_idx, 0, "Да");
    let layout = w20_draw_panel(&mut app, &ctx, None, false).unwrap();
    w20_draw_panel(&mut app, &ctx, Some(layout.add.center()), true);
    assert_eq!(app.session.list.as_ref().unwrap().filters().len(), 1);

    // Hide «Комментарий» by clicking its checkbox.
    let layout = w20_draw_panel(&mut app, &ctx, None, false).unwrap();
    let hide_rect = layout
        .col_toggle
        .iter()
        .find(|(_, k)| k.eq_ignore_ascii_case("Комментарий"))
        .map(|(r, _)| *r)
        .expect("column toggle for Комментарий");
    w20_draw_panel(&mut app, &ctx, Some(hide_rect.center()), true);
    assert!(app
        .session
        .list
        .as_ref()
        .unwrap()
        .columns()
        .iter()
        .all(|c| !c.key.eq_ignore_ascii_case("Комментарий")));

    // Move «Дата» down with its ↓ button (layout order is Дата, Номер, …).
    let layout = w20_draw_panel(&mut app, &ctx, None, false).unwrap();
    let down_rect = layout
        .col_down
        .iter()
        .find(|(_, k)| k.eq_ignore_ascii_case("Дата"))
        .map(|(r, _)| *r)
        .expect("column down for Дата");
    w20_draw_panel(&mut app, &ctx, Some(down_rect.center()), true);
    assert_eq!(
        app.session
            .list
            .as_ref()
            .unwrap()
            .columns()
            .first()
            .map(|c| c.key.as_str()),
        Some("Номер")
    );

    // Close panel and sort by the Дата header (click).
    let layout = w20_draw_panel(&mut app, &ctx, None, false).unwrap();
    w20_draw_panel(&mut app, &ctx, Some(layout.close.center()), true);
    assert!(!app.doc_filter_menu);
    let (cols, widths) = {
        let list = app.session.list.as_ref().unwrap();
        let cols = list.columns();
        let widths = list_column_widths(&cols, 800.0 - 16.0);
        (cols, widths)
    };
    let date_idx = cols
        .iter()
        .position(|c| c.key.eq_ignore_ascii_case("Дата"))
        .unwrap();
    let date_x: f32 = widths[..date_idx].iter().sum::<f32>() + widths[date_idx] / 2.0;
    w20_draw_doc(
        &mut app,
        &ctx,
        Some(egui::pos2(date_x, 52.0 + 30.0 + 14.0)),
        true,
    );
    assert_eq!(
        app.session
            .list
            .as_ref()
            .unwrap()
            .sort_direction("Дата"),
        Some(true)
    );

    // Search text is saved together with the view.
    app.doc_search = "00000001".into();
    app.save_current_list_settings();
    let stored = stored_list_settings("w20_anna", "Заказы").expect("saved for anna");
    assert_eq!(stored.filters.len(), 1);
    assert_eq!(stored.sorts.len(), 1);
    assert!(stored
        .hidden_columns
        .iter()
        .any(|h| h.eq_ignore_ascii_case("Комментарий")));
    assert!(!stored.column_order.is_empty());
    assert_eq!(stored.search, "00000001");

    // Close and reopen the list for the same user: everything is restored.
    app.session.list = None;
    let (ok, _) = app.session.apply_op("enterprise.openSection", "", "Заказы");
    assert!(ok);
    app.doc_search.clear();
    w20_draw_doc(&mut app, &ctx, None, false);
    {
        let list = app.session.list.as_ref().unwrap();
        assert_eq!(list.filters().len(), 1);
        assert_eq!(list.sort_direction("Дата"), Some(true));
        assert!(list
            .columns()
            .iter()
            .all(|c| !c.key.eq_ignore_ascii_case("Комментарий")));
        assert_eq!(
            list.columns().first().map(|c| c.key.as_str()),
            Some("Номер")
        );
        assert_eq!(list.filtered_rows(), vec![0]); // posted + number search
    }
    assert_eq!(app.doc_search, "00000001");

    // Another user starts with default settings (no leakage).
    app.session.logout();
    app.session.login("w20_boris").unwrap();
    app.session.list = None;
    let (ok, _) = app.session.apply_op("enterprise.openSection", "", "Заказы");
    assert!(ok);
    app.doc_search.clear();
    w20_draw_doc(&mut app, &ctx, None, false);
    {
        let list = app.session.list.as_ref().unwrap();
        assert!(list.filters().is_empty());
        assert_eq!(list.sort_direction("Дата"), None);
        assert!(list
            .columns()
            .iter()
            .any(|c| c.key.eq_ignore_ascii_case("Комментарий")));
        assert_eq!(list.filtered_rows(), vec![0, 1]);
    }
    assert!(stored_list_settings("w20_boris", "Заказы").is_none());

    // Switching back restores Анна's settings.
    app.session.logout();
    app.session.login("w20_anna").unwrap();
    app.session.list = None;
    let (ok, _) = app.session.apply_op("enterprise.openSection", "", "Заказы");
    assert!(ok);
    app.doc_search.clear();
    w20_draw_doc(&mut app, &ctx, None, false);
    assert_eq!(app.session.list.as_ref().unwrap().filters().len(), 1);
    assert_eq!(
        app.session
            .list
            .as_ref()
            .unwrap()
            .sort_direction("Дата"),
        Some(true)
    );

    // «Сбросить всё» in the panel clears filters, sort, columns and search.
    w20_draw_doc(&mut app, &ctx, Some(w20_filter_btn_center()), true);
    let layout = w20_draw_panel(&mut app, &ctx, None, false).unwrap();
    w20_draw_panel(&mut app, &ctx, Some(layout.reset_all.center()), true);
    {
        let list = app.session.list.as_ref().unwrap();
        assert!(list.filters().is_empty());
        assert!(list.sort_keys().is_empty());
        assert!(list
            .columns()
            .iter()
            .any(|c| c.key.eq_ignore_ascii_case("Комментарий")));
        assert_eq!(
            list.columns().first().map(|c| c.key.as_str()),
            Some("Дата")
        );
        assert_eq!(list.filtered_rows(), vec![0, 1]);
    }
    assert!(app.doc_search.is_empty());
    assert!(app.catalog_filter_marked == false);
}

#[test]
fn w20_register_list_filter_button_opens_panel_and_persists() {
    reset_list_view_store();
    report_ui::close();
    let ctx = egui::Context::default();
    let mut app = App::blank();
    app.session = Session::new();
    app.session.seed_gui_demo();
    let nom = app
        .session
        .db
        .create_catalog_item("Номенклатура", "", "Товар для регистра")
        .unwrap();
    let mut form = ItemForm::new_document(&app.session.db, "Заказы").unwrap();
    form.set_field("Дата", Value::String("10.01.2026 10:00:00".into()))
        .unwrap();
    let row = form.add_table_row("Товары").unwrap();
    form.set_cell("Товары", row, "Номенклатура", Value::Ref(nom))
        .unwrap();
    form.set_cell("Товары", row, "Количество", Value::Number(3.0))
        .unwrap();
    form.write(&mut app.session.db).unwrap();
    form.post(&mut app.session.db).unwrap();
    app.register_list = Some(RegisterListForm::open(&app.session.db, "ОстаткиТоваров").unwrap());

    // Register command bar has an «Отбор» button; clicking it opens the panel.
    let reg_filter_btn = egui::pos2(236.0 + 45.0, 52.0 + 13.0);
    w20_draw_register(&mut app, &ctx, Some(reg_filter_btn), true);
    assert!(app.doc_filter_menu);
    let cols = app.register_list.as_ref().unwrap().all_columns();
    let qty_idx = cols
        .iter()
        .position(|c| c.key.eq_ignore_ascii_case("Количество"))
        .expect("register has Количество column");
    let op_more_eq = CompareOp::ALL
        .iter()
        .position(|op| *op == CompareOp::MoreEq)
        .unwrap();
    set_filter_panel_draft(qty_idx, op_more_eq, "2");
    let layout = w20_draw_panel(&mut app, &ctx, None, false).unwrap();
    w20_draw_panel(&mut app, &ctx, Some(layout.add.center()), true);
    {
        let reg = app.register_list.as_ref().unwrap();
        assert_eq!(reg.filters().len(), 1);
        assert_eq!(reg.filtered_rows(), vec![0]);
    }
    // Hide a register column through the panel.
    let layout = w20_draw_panel(&mut app, &ctx, None, false).unwrap();
    let hide_rect = layout
        .col_toggle
        .iter()
        .find(|(_, k)| k.eq_ignore_ascii_case("Регистратор"))
        .map(|(r, _)| *r)
        .expect("column toggle for Регистратор");
    w20_draw_panel(&mut app, &ctx, Some(hide_rect.center()), true);
    assert!(app
        .register_list
        .as_ref()
        .unwrap()
        .list
        .columns()
        .iter()
        .all(|c| !c.key.eq_ignore_ascii_case("Регистратор")));
    assert_eq!(
        stored_list_settings(&app.current_user_key(), "ОстаткиТоваров")
            .unwrap()
            .filters
            .len(),
        1
    );

    // Reopen the register list: the stored settings are restored.
    app.register_list = Some(RegisterListForm::open(&app.session.db, "ОстаткиТоваров").unwrap());
    let layout = w20_draw_panel(&mut app, &ctx, None, false).unwrap();
    assert!(layout.rect.width() >= 360.0);
    let reg = app.register_list.as_ref().unwrap();
    assert_eq!(reg.filters().len(), 1);
    assert_eq!(reg.filtered_rows(), vec![0]);
    assert!(reg
        .list
        .columns()
        .iter()
        .all(|c| !c.key.eq_ignore_ascii_case("Регистратор")));
}

#[test]
fn appearance_colors_parse_hex_web_and_style_values() {
    assert_eq!(
        parse_ui_color(Some("#FF0000")),
        Some(egui::Color32::from_rgb(0xFF, 0x00, 0x00))
    );
    assert_eq!(
        parse_ui_color(Some("00FF00")),
        Some(egui::Color32::from_rgb(0x00, 0xFF, 0x00))
    );
    assert_eq!(
        parse_ui_color(Some("web:DarkGreen")),
        Some(egui::Color32::from_rgb(0x00, 0x64, 0x00))
    );
    assert_eq!(
        parse_ui_color(Some("web:Sienna")),
        Some(egui::Color32::from_rgb(0xA0, 0x52, 0x2D))
    );
    assert_eq!(
        parse_ui_color(Some("style:NegativeTextColor")),
        Some(egui::Color32::from_rgb(0xC0, 0x20, 0x20))
    );
    // Unknown palette styles and palette GUIDs are ignored (caller keeps default).
    assert_eq!(parse_ui_color(Some("0:a52cf71c-aa1d-4eaa-9366-ae74")), None);
    assert_eq!(parse_ui_color(Some("style:UnknownColor")), None);
    assert_eq!(parse_ui_color(None), None);
}

#[test]
fn conditional_appearance_highlights_doc_list_rows_and_cells() {
    use remove_1c::forms::managed::{
        AppearanceCondition, AppearanceFormat, AppearanceItem, Comparison,
    };
    report_ui::close();
    let mut app = app_with_layout_list(
        "Заказы",
        "Реестр заказов",
        &[("Номер", "Номер заказа"), ("Дата", "Дата заказа"), ("Проведен", "Проведён")],
    );
    {
        let list = app.session.list.as_mut().unwrap();
        list.model.add_appearance(
            AppearanceItem::new("Проведён", "Проведённые строки")
                .with_target("Список")
                .with_condition(AppearanceCondition::new(
                    "Проведен",
                    Comparison::Eq,
                    Value::Bool(true),
                ))
                .with_format(AppearanceFormat {
                    back_color: Some("#FFF8CB".into()),
                    ..Default::default()
                }),
        );
        list.model.add_appearance(
            AppearanceItem::new("Номер", "Номер заполнен")
                .with_target("Номер")
                .with_condition(AppearanceCondition::new(
                    "Дата",
                    Comparison::IsFilled,
                    Value::Undefined,
                ))
                .with_format(AppearanceFormat {
                    text_color: Some("web:Red".into()),
                    text: Some("№".into()),
                    ..Default::default()
                }),
        );
        list.model.add_appearance(
            AppearanceItem::new("СкрытьПроведен", "Скрыть непроведённые")
                .with_target("Проведен")
                .with_condition(AppearanceCondition::new(
                    "Проведен",
                    Comparison::Eq,
                    Value::Bool(false),
                ))
                .with_format(AppearanceFormat {
                    visible: Some(false),
                    ..Default::default()
                }),
        );
    }
    let list = app.session.list.as_ref().unwrap();
    let table_names = list.model.list_table_names();
    assert!(
        table_names.iter().any(|n| n.eq_ignore_ascii_case("Список")),
        "list table names: {:?}",
        table_names
    );
    let posted = list
        .rows
        .iter()
        .find(|r| r.posted)
        .expect("seeded posted document");
    let unposted = list
        .rows
        .iter()
        .find(|r| !r.posted)
        .expect("seeded unposted document");
    let number_col = list_column_specs(&list.model)
        .into_iter()
        .find(|c| c.key.eq_ignore_ascii_case("Номер"))
        .expect("number column");
    let posted_col = list_column_specs(&list.model)
        .into_iter()
        .find(|c| c.key.eq_ignore_ascii_case("Проведен"))
        .expect("posted column");

    let row_fmt = list_row_appearance(&list.model, &table_names, &posted.values);
    assert_eq!(row_fmt.back_color.as_deref(), Some("#FFF8CB"));
    let number_fmt =
        list_cell_appearance(&list.model, &table_names, &number_col, &posted.values);
    assert_eq!(number_fmt.text_color.as_deref(), Some("web:Red"));
    assert_eq!(number_fmt.text.as_deref(), Some("№"));
    assert_eq!(
        appearance_display_text(&number_fmt, &posted.values, &posted.key),
        "№"
    );
    let hidden_fmt =
        list_cell_appearance(&list.model, &table_names, &posted_col, &unposted.values);
    assert!(appearance_hidden(&hidden_fmt));
    let visible_fmt =
        list_cell_appearance(&list.model, &table_names, &posted_col, &posted.values);
    assert!(!appearance_hidden(&visible_fmt));
    // A rule selecting only the column does not hit an unrelated column.
    let date_col = list_column_specs(&list.model)
        .into_iter()
        .find(|c| c.key.eq_ignore_ascii_case("Дата"))
        .expect("date column");
    let date_fmt =
        list_cell_appearance(&list.model, &table_names, &date_col, &posted.values);
    assert_eq!(date_fmt.text_color, None);

    // Real painter path applies the colors: the conditional background and
    // red text are present in the frame shapes, and the hidden cell text is
    // not painted.
    app.doc_sel = usize::MAX;
    let ctx = egui::Context::default();
    let mut out = ctx.run_pass(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_doc_list(
                &p,
                egui::pos2(0.0, -CONTENT_Y),
                800.0,
                650.0,
                None,
                false,
                false,
                1.0,
            );
        },
    );
    out.textures_delta.clear();
    let bg = egui::Color32::from_rgb(0xFF, 0xF8, 0xCB);
    let red = egui::Color32::from_rgb(0xFF, 0x00, 0x00);
    let has_bg = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Rect(rect) => rect.fill == bg,
        _ => false,
    });
    let has_red_text = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Text(text) => {
            text.fallback_color == red || text.override_text_color == Some(red)
        }
        _ => false,
    });
    assert!(has_bg, "conditional row background must be painted");
    assert!(has_red_text, "conditional cell text color must be painted");
    let has_no_special = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Text(text) => text.galley.text().contains("№"),
        _ => false,
    });
    assert!(has_no_special, "conditional Текст override must be painted");
}

#[test]
fn conditional_appearance_formats_item_fields_and_table_cells() {
    use remove_1c::forms::managed::{
        AppearanceCondition, AppearanceFormat, AppearanceItem, Comparison,
    };
    use remove_1c::meta::form_layout::FormLayoutElementKind as K;
    let el = |tag: i64,
              name: &str,
              parent: Option<usize>,
              kind: K,
              title: Option<&str>,
              path: Option<&str>| {
        remove_1c::meta::form_layout::FormLayoutElement {
            tag,
            name: name.into(),
            parent,
            kind,
            title: title.map(str::to_string),
            data_path: path.map(str::to_string),
            ..Default::default()
        }
    };
    let elements = vec![
        el(22, "ГруппаДанные", None, K::Group, Some("Данные"), None),
        el(
            37,
            "Наименование",
            Some(0),
            K::Field,
            Some("Наименование"),
            Some("Наименование"),
        ),
        el(37, "Флаг", Some(0), K::CheckBox, Some("Флаг"), Some("Флаг")),
        el(55, "Товары", Some(0), K::Table, Some("Товары"), Some("Товары")),
        el(
            37,
            "ТоварыНоменклатура",
            Some(3),
            K::Field,
            Some("Номенклатура"),
            Some("Товары.Номенклатура"),
        ),
    ];
    let mut app = app_with_configured_item("", elements);
    {
        let item = app.session.item.as_mut().unwrap();
        item.fields.clear();
        item.fields
            .insert("Наименование".into(), Value::String("Товар А".into()));
        item.fields.insert("Флаг".into(), Value::Bool(false));
        item.tables.clear();
        let mut row = remove_1c::core::RowMap::new();
        row.insert("Номенклатура".to_string(), Value::String("Товар".into()));
        item.tables.insert("Товары".into(), vec![row]);
        item.model.add_appearance(
            AppearanceItem::new("Наименование", "Особое наименование")
                .with_target("Наименование")
                .with_format(AppearanceFormat {
                    back_color: Some("#FFF8CB".into()),
                    text_color: Some("web:DarkGreen".into()),
                    text: Some("Особое".into()),
                    ..Default::default()
                }),
        );
        item.model.add_appearance(
            AppearanceItem::new("СкрытьФлаг", "Скрыть флаг")
                .with_target("Флаг")
                .with_format(AppearanceFormat {
                    visible: Some(false),
                    ..Default::default()
                }),
        );
        item.model.add_appearance(
            AppearanceItem::new("Строка", "Строка таблицы")
                .with_target("ТоварыНоменклатура")
                .with_condition(AppearanceCondition::new(
                    "Номенклатура",
                    Comparison::Eq,
                    Value::String("Товар".into()),
                ))
                .with_format(AppearanceFormat {
                    back_color: Some("#E0FFE0".into()),
                    ..Default::default()
                }),
        );
    }
    let model = app.session.item.as_ref().unwrap().model.clone();
    let mut values = BTreeMap::new();
    values.insert("Наименование".into(), Value::String("Товар А".into()));
    values.insert("Флаг".into(), Value::Bool(false));
    let name_fmt = model.appearance_format_for("Наименование", &values);
    assert_eq!(name_fmt.back_color.as_deref(), Some("#FFF8CB"));
    assert_eq!(name_fmt.text_color.as_deref(), Some("web:DarkGreen"));
    assert_eq!(
        appearance_display_text(&name_fmt, &values, "Товар А"),
        "Особое"
    );
    assert!(!model.element_visible("Флаг", &values));
    let mut row_values = values.clone();
    row_values.insert("Номенклатура".into(), Value::String("Товар".into()));
    let cell_fmt =
        model.appearance_format_for_names(&["Товары", "ТоварыНоменклатура"], &row_values);
    assert_eq!(cell_fmt.back_color.as_deref(), Some("#E0FFE0"));
    assert_eq!(
        list_cell_appearance(
            &model,
            &[],
            &ListColumn {
                name: "ТоварыНоменклатура".into(),
                data_path: "Товары.Номенклатура".into(),
                key: "Номенклатура".into(),
                title: "Номенклатура".into(),
                visible: true,
                width: None,
                checkbox: false,
            },
            &row_values
        )
        .back_color
        .as_deref(),
        Some("#E0FFE0")
    );

    let ctx = egui::Context::default();
    let mut out = ctx.run_pass(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_generic_item(
                &p,
                egui::pos2(0.0, -CONTENT_Y),
                800.0,
                None,
                false,
                1.0,
            );
        },
    );
    out.textures_delta.clear();
    let field_bg = egui::Color32::from_rgb(0xFF, 0xF8, 0xCB);
    let cell_bg = egui::Color32::from_rgb(0xE0, 0xFF, 0xE0);
    let has_field_bg = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Rect(rect) => rect.fill == field_bg,
        _ => false,
    });
    let has_cell_bg = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Rect(rect) => rect.fill == cell_bg,
        _ => false,
    });
    assert!(has_field_bg, "conditional field background must be painted");
    assert!(has_cell_bg, "conditional table cell background must be painted");
    let has_override_text = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Text(text) => text.galley.text().contains("Особое"),
        _ => false,
    });
    assert!(has_override_text, "conditional Текст must be painted");
    let hides_flag_label = !out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Text(text) => text.galley.text() == "Флаг",
        _ => false,
    });
    assert!(hides_flag_label, "hidden field label must not be painted");
}

#[test]
fn conditional_appearance_highlights_catalog_list_rows() {
    use remove_1c::forms::managed::{
        AppearanceCondition, AppearanceFormat, AppearanceItem, Comparison,
    };
    report_ui::close();
    let mut app = app_with_layout_list(
        "Номенклатура",
        "Список товаров",
        &[("Наименование", "Товар"), ("Код", "Артикул")],
    );
    {
        let list = app.session.list.as_mut().unwrap();
        list.model.add_appearance(
            AppearanceItem::new("Товар", "Строки с кодом")
                .with_target("Список")
                .with_condition(AppearanceCondition::new(
                    "Код",
                    Comparison::IsFilled,
                    Value::Undefined,
                ))
                .with_format(AppearanceFormat {
                    back_color: Some("#FFF8CB".into()),
                    ..Default::default()
                }),
        );
    }
    let list = app.session.list.as_ref().unwrap();
    let table_names = list.model.list_table_names();
    let row = list.rows.first().expect("seeded catalog row");
    let row_fmt = list_row_appearance(&list.model, &table_names, &row.values);
    assert_eq!(row_fmt.back_color.as_deref(), Some("#FFF8CB"));
    let ctx = egui::Context::default();
    let mut out = ctx.run_pass(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_catalog_list(
                &p,
                egui::pos2(0.0, -CONTENT_Y),
                800.0,
                650.0,
                None,
                false,
                false,
                1.0,
            );
        },
    );
    out.textures_delta.clear();
    let bg = egui::Color32::from_rgb(0xFF, 0xF8, 0xCB);
    assert!(out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Rect(rect) => rect.fill == bg,
        _ => false,
    }));
}

// ---- W22-A: persisted list settings & register/choice appearance -----------

fn w22_temp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "remove1c-gui-w22-{}-{}-{}",
        tag,
        std::process::id(),
        nanos
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Opens the panel of the current document list, adds a filter, closes it.
fn w22_add_doc_filter(app: &mut App, ctx: &egui::Context, field: &str, value: &str) {
    w20_draw_doc(app, ctx, Some(w20_filter_btn_center()), true);
    assert!(app.doc_filter_menu, "filter button opens the panel");
    let cols = app.session.list.as_ref().unwrap().all_columns();
    let idx = cols
        .iter()
        .position(|c| c.key.eq_ignore_ascii_case(field))
        .unwrap_or_else(|| panic!("no column {}", field));
    set_filter_panel_draft(idx, 0, value);
    let layout = w20_draw_panel(app, ctx, None, false).expect("panel layout");
    w20_draw_panel(app, ctx, Some(layout.add.center()), true);
    let layout = w20_draw_panel(app, ctx, None, false).expect("panel layout");
    w20_draw_panel(app, ctx, Some(layout.close.center()), true);
    assert!(!app.doc_filter_menu);
}

fn w22_open_doc_list(app: &mut App, ctx: &egui::Context, user: &str) {
    app.session.logout();
    app.session.login(user).unwrap();
    app.session.list = None;
    let (ok, detail) = app.session.apply_op("enterprise.openSection", "", "Заказы");
    assert!(ok, "openSection failed: {}", detail);
    app.doc_search.clear();
    w20_draw_doc(app, ctx, None, false);
}

#[test]
fn w22_list_settings_persist_to_disk_restore_isolate_and_reset() {
    reset_list_view_store();
    report_ui::close();
    let dir = w22_temp_dir("persist");
    let path = dir.join("list-settings.txt");
    set_list_settings_path(Some(path.clone()));
    let ctx = egui::Context::default();

    // Anna filters Заказы by Проведен = Да -> saved to the temp file.
    let mut app = demo_app_with_list("Заказы");
    app.session.login("w22_anna").unwrap();
    w20_draw_doc(&mut app, &ctx, None, false);
    w22_add_doc_filter(&mut app, &ctx, "Проведен", "Да");
    {
        let list = app.session.list.as_ref().unwrap();
        assert_eq!(list.filters().len(), 1);
        assert_eq!(list.filters()[0].value, Value::Bool(true));
        assert_eq!(list.filtered_rows(), vec![0]);
    }
    drop(app);
    assert!(path.exists(), "list-settings file must be written");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("remove1c-list-settings 1"), "{}", text);
    assert!(text.contains("w22_anna"));
    assert!(!text.contains("w22_boris"));

    // Simulated restart (memory cleared, same path): Anna's filter returns.
    clear_list_view_memory();
    let mut app = demo_app_with_list("Заказы");
    app.session.login("w22_anna").unwrap();
    w20_draw_doc(&mut app, &ctx, None, false);
    {
        let list = app.session.list.as_ref().unwrap();
        assert_eq!(list.filters().len(), 1);
        assert_eq!(list.filters()[0].value, Value::Bool(true));
        assert_eq!(list.filtered_rows(), vec![0]);
    }
    assert_eq!(
        stored_list_settings("w22_anna", "Заказы")
            .expect("anna loaded from disk")
            .filters
            .len(),
        1
    );

    // Boris starts from defaults (isolation) and saves his own filter.
    w22_open_doc_list(&mut app, &ctx, "w22_boris");
    assert!(app.session.list.as_ref().unwrap().filters().is_empty());
    assert_eq!(
        app.session.list.as_ref().unwrap().filtered_rows(),
        vec![0, 1]
    );
    assert!(stored_list_settings("w22_boris", "Заказы").is_none());
    w22_add_doc_filter(&mut app, &ctx, "Проведен", "Нет");
    assert_eq!(
        app.session.list.as_ref().unwrap().filters()[0].value,
        Value::Bool(false)
    );
    drop(app);

    // Second restart: both users keep their own filters.
    clear_list_view_memory();
    let mut app = demo_app_with_list("Заказы");
    app.session.login("w22_anna").unwrap();
    w20_draw_doc(&mut app, &ctx, None, false);
    assert_eq!(
        app.session.list.as_ref().unwrap().filters()[0].value,
        Value::Bool(true)
    );
    w22_open_doc_list(&mut app, &ctx, "w22_boris");
    assert_eq!(
        app.session.list.as_ref().unwrap().filters()[0].value,
        Value::Bool(false)
    );

    // «Сбросить всё» for Anna removes only her persisted entry.
    w22_open_doc_list(&mut app, &ctx, "w22_anna");
    w20_draw_doc(&mut app, &ctx, Some(w20_filter_btn_center()), true);
    let layout = w20_draw_panel(&mut app, &ctx, None, false).expect("panel layout");
    w20_draw_panel(&mut app, &ctx, Some(layout.reset_all.center()), true);
    assert!(app.session.list.as_ref().unwrap().filters().is_empty());
    assert!(stored_list_settings("w22_anna", "Заказы").is_none());
    assert_eq!(
        stored_list_settings("w22_boris", "Заказы")
            .expect("boris still saved")
            .filters
            .len(),
        1
    );
    drop(app);

    // Third restart: the reset survives; Boris's settings are intact.
    clear_list_view_memory();
    let mut app = demo_app_with_list("Заказы");
    app.session.login("w22_anna").unwrap();
    w20_draw_doc(&mut app, &ctx, None, false);
    assert!(app.session.list.as_ref().unwrap().filters().is_empty());
    assert_eq!(
        app.session.list.as_ref().unwrap().filtered_rows(),
        vec![0, 1]
    );
    w22_open_doc_list(&mut app, &ctx, "w22_boris");
    assert_eq!(
        app.session.list.as_ref().unwrap().filters()[0].value,
        Value::Bool(false)
    );

    reset_list_view_store();
    report_ui::close();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn w22_corrupt_list_settings_file_falls_back_to_defaults_and_recovers() {
    reset_list_view_store();
    report_ui::close();
    let dir = w22_temp_dir("corrupt");
    let path = dir.join("list-settings.txt");
    std::fs::write(&path, b"garbage\n\xff\xfeentry\n").unwrap();
    set_list_settings_path(Some(path.clone()));
    let ctx = egui::Context::default();
    let mut app = demo_app_with_list("Заказы");
    w20_draw_doc(&mut app, &ctx, None, false);
    assert!(app.session.list.as_ref().unwrap().filters().is_empty());
    assert_eq!(
        app.session.list.as_ref().unwrap().filtered_rows(),
        vec![0, 1]
    );
    // A later change rewrites a valid file.
    w22_add_doc_filter(&mut app, &ctx, "Проведен", "Да");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("remove1c-list-settings 1"), "{}", text);
    reset_list_view_store();
    report_ui::close();
    let _ = std::fs::remove_dir_all(&dir);
}

fn w22_register_app() -> App {
    let mut app = App::blank();
    app.session = Session::new();
    app.session.seed_gui_demo();
    let nom = app
        .session
        .db
        .create_catalog_item("Номенклатура", "", "Товар для регистра")
        .unwrap();
    for (date, qty) in [("10.01.2026 10:00:00", 1.0), ("11.01.2026 10:00:00", 3.0)] {
        let mut form = ItemForm::new_document(&app.session.db, "Заказы").unwrap();
        form.set_field("Дата", Value::String(date.into())).unwrap();
        let row = form.add_table_row("Товары").unwrap();
        form.set_cell("Товары", row, "Номенклатура", Value::Ref(nom.clone()))
            .unwrap();
        form.set_cell("Товары", row, "Количество", Value::Number(qty))
            .unwrap();
        form.write(&mut app.session.db).unwrap();
        form.post(&mut app.session.db).unwrap();
    }
    app.register_list = Some(RegisterListForm::open(&app.session.db, "ОстаткиТоваров").unwrap());
    app
}

#[test]
fn w22_register_list_applies_conditional_appearance_to_rows_and_cells() {
    use remove_1c::forms::managed::{
        AppearanceCondition, AppearanceFormat, AppearanceItem, Comparison,
    };
    reset_list_view_store();
    report_ui::close();
    let mut app = w22_register_app();
    let (big, small, small_period, big_period) = {
        let reg = app.register_list.as_mut().unwrap();
        let qty = |r: &ListRow| match r.values.get("Количество") {
            Some(Value::Number(n)) => *n,
            _ => -1.0,
        };
        let big = reg
            .list
            .rows
            .iter()
            .position(|r| (qty(r) - 3.0).abs() < 1e-9)
            .expect("row with quantity 3");
        let small = reg
            .list
            .rows
            .iter()
            .position(|r| (qty(r) - 1.0).abs() < 1e-9)
            .expect("row with quantity 1");
        let small_period = reg.list.rows[small].values["Период"].to_1c_string();
        let big_period = reg.list.rows[big].values["Период"].to_1c_string();
        reg.list.model.add_appearance(
            AppearanceItem::new("Строка", "Большое количество")
                .with_target("Список")
                .with_condition(AppearanceCondition::new(
                    "Количество",
                    Comparison::Ge,
                    Value::Number(2.0),
                ))
                .with_format(AppearanceFormat {
                    back_color: Some("#FFF8CB".into()),
                    ..Default::default()
                }),
        );
        reg.list.model.add_appearance(
            AppearanceItem::new("Количество", "Красное количество")
                .with_target("Количество")
                .with_condition(AppearanceCondition::new(
                    "Количество",
                    Comparison::Ge,
                    Value::Number(2.0),
                ))
                .with_format(AppearanceFormat {
                    text_color: Some("web:Red".into()),
                    text: Some("Много".into()),
                    ..Default::default()
                }),
        );
        reg.list.model.add_appearance(
            AppearanceItem::new("Скрыть период", "Скрыть период")
                .with_target("Период")
                .with_condition(AppearanceCondition::new(
                    "Количество",
                    Comparison::Ge,
                    Value::Number(2.0),
                ))
                .with_format(AppearanceFormat {
                    visible: Some(false),
                    ..Default::default()
                }),
        );
        (big, small, small_period, big_period)
    };
    let cols = app.register_list.as_ref().unwrap().all_columns();
    let period_col = cols
        .iter()
        .find(|c| c.key.eq_ignore_ascii_case("Период"))
        .expect("register has Период column");
    {
        let reg = app.register_list.as_ref().unwrap();
        assert!(!reg.cell_visible(big, period_col));
        assert!(reg.cell_visible(small, period_col));
    }
    let ctx = egui::Context::default();
    let mut out = ctx.run_pass(w20_screen_input(), |ctx| {
        let p = ctx.layer_painter(egui::LayerId::background());
        app.draw_register_list(&p, w20_base(), 800.0, 650.0, None, false, 1.0);
    });
    out.textures_delta.clear();
    let bg = egui::Color32::from_rgb(0xFF, 0xF8, 0xCB);
    let red = egui::Color32::from_rgb(0xFF, 0x00, 0x00);
    let has_bg = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Rect(rect) => rect.fill == bg,
        _ => false,
    });
    let has_red_text = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Text(t) => t.fallback_color == red || t.override_text_color == Some(red),
        _ => false,
    });
    let has_override = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Text(t) => t.galley.text().contains("Много"),
        _ => false,
    });
    let hides_big_period = !out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Text(t) => t.galley.text().contains(&big_period),
        _ => false,
    });
    let shows_small_period = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Text(t) => t.galley.text().contains(&small_period),
        _ => false,
    });
    assert!(has_bg, "conditional register row background must be painted");
    assert!(has_red_text, "conditional register cell text color must be painted");
    assert!(has_override, "conditional Текст override must be painted");
    assert!(hides_big_period, "hidden register cell must not be painted");
    assert!(shows_small_period, "non-hidden register cell must be painted");
    reset_list_view_store();
    report_ui::close();
}

#[test]
fn w22_choice_form_applies_conditional_appearance_in_painter() {
    use remove_1c::forms::managed::{
        AppearanceCondition, AppearanceFormat, AppearanceItem, Comparison,
    };
    reset_list_view_store();
    report_ui::close();
    let mut app = App::blank();
    app.session = Session::new();
    app.session.seed_gui_demo();
    for (name, price) in [("Дешёвый", 3.0), ("Дорогой", 30.0)] {
        let mut form = ItemForm::new_catalog(&app.session.db, "Номенклатура").unwrap();
        form.set_field("Наименование", Value::String(name.into()))
            .unwrap();
        form.set_field("Цена", Value::Number(price)).unwrap();
        form.write(&mut app.session.db).unwrap();
    }
    let mut choice = ChoiceForm::open(&app.session.db, "Номенклатура").unwrap();
    choice.refresh(&app.session.db);
    let expensive = choice
        .list
        .rows
        .iter()
        .position(|r| r.description == "Дорогой")
        .expect("Дорогой row");
    let cheap = choice
        .list
        .rows
        .iter()
        .position(|r| r.description == "Дешёвый")
        .expect("Дешёвый row");
    let expensive_code = choice.list.rows[expensive].key.clone();
    let cheap_code = choice.list.rows[cheap].key.clone();
    choice.list.model.add_appearance(
        AppearanceItem::new("Строка", "Дорогие товары")
            .with_target("Список")
            .with_condition(AppearanceCondition::new(
                "Цена",
                Comparison::Gt,
                Value::Number(10.0),
            ))
            .with_format(AppearanceFormat {
                back_color: Some("#E0FFE0".into()),
                ..Default::default()
            }),
    );
    choice.list.model.add_appearance(
        AppearanceItem::new("Наименование", "Особое наименование")
            .with_target("Наименование")
            .with_condition(AppearanceCondition::new(
                "Цена",
                Comparison::Gt,
                Value::Number(10.0),
            ))
            .with_format(AppearanceFormat {
                text_color: Some("web:DarkGreen".into()),
                text: Some("ОСОБЫЙ ТОВАР".into()),
                ..Default::default()
            }),
    );
    choice.list.model.add_appearance(
        AppearanceItem::new("Скрыть код", "Скрыть код")
            .with_target("Код")
            .with_condition(AppearanceCondition::new(
                "Цена",
                Comparison::Gt,
                Value::Number(10.0),
            ))
            .with_format(AppearanceFormat {
                visible: Some(false),
                ..Default::default()
            }),
    );
    let ctx = egui::Context::default();
    let mut out = ctx.run_pass(w20_screen_input(), |ctx| {
        let p = ctx.layer_painter(egui::LayerId::background());
        let clicked = App::draw_choice_form_view(
            &choice,
            None,
            &p,
            w20_base(),
            800.0,
            650.0,
            None,
            false,
        );
        assert!(clicked.is_none());
    });
    out.textures_delta.clear();
    let bg = egui::Color32::from_rgb(0xE0, 0xFF, 0xE0);
    let green = egui::Color32::from_rgb(0x00, 0x64, 0x00);
    let has_bg = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Rect(rect) => rect.fill == bg,
        _ => false,
    });
    let has_green_text = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Text(t) => {
            t.fallback_color == green || t.override_text_color == Some(green)
        }
        _ => false,
    });
    let has_override = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Text(t) => t.galley.text().contains("ОСОБЫЙ ТОВАР"),
        _ => false,
    });
    let hides_expensive_code = !out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Text(t) => t.galley.text().contains(&expensive_code),
        _ => false,
    });
    let shows_cheap_code = out.shapes.iter().any(|cs| match &cs.shape {
        egui::Shape::Text(t) => t.galley.text().contains(&cheap_code),
        _ => false,
    });
    assert!(has_bg, "conditional choice row background must be painted");
    assert!(has_green_text, "conditional choice cell text color must be painted");
    assert!(has_override, "conditional choice Текст override must be painted");
    assert!(hides_expensive_code, "hidden choice cell must not be painted");
    assert!(shows_cheap_code, "non-hidden choice cell must be painted");
    reset_list_view_store();
    report_ui::close();
}

#[test]
fn report_form_dcs_schema_button_result_and_preview() {
    let schema_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetQuery">
      <name>НаборДанных1</name>
      <field xsi:type="DataSetFieldField"><dataPath>Наименование</dataPath><field>Наименование</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Цена</dataPath><field>Цена</field></field>
      <query>ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура</query>
    </dataSet>
  </dataCompositionSchema>
</SchemaFile>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <selection>
    <item xsi:type="SelectedItemField"><field>Наименование</field></item>
    <item xsi:type="SelectedItemField"><field>Цена</field></item>
  </selection>
</Settings>"#;
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::new();
    let obj = test_meta_object("ОтчетСКД", "Отчёт СКД", ObjectKind::Report);
    app.session.db.config.objects.push(obj);
    app.session
        .db
        .config
        .object_extras
        .insert(
            "ОтчетСКД".into(),
            remove_1c::meta::ObjectExtras {
                dcs_templates: vec![remove_1c::meta::DcsTemplateDef {
                    guid: "eeeeeeee-0000-0000-0000-000000000020".into(),
                    name: "ОсновнаяСхемаКомпоновкиДанных".into(),
                    synonym: "Основная схема компоновки данных".into(),
                    schema_xml: Some(schema_xml.into()),
                    settings_xml: vec![settings_xml.into()],
                }],
                ..Default::default()
            },
        );
    let item = app
        .session
        .db
        .create_catalog_item("Номенклатура", "", "Товар")
        .unwrap();
    app.session
        .db
        .catalog_item_mut("Номенклатура", &item.key)
        .unwrap()
        .attrs
        .insert("Цена".into(), Value::Number(42.0));
    let form = remove_1c::forms::ObjectForm::open(&mut app.session.db, "ОтчетСКД", None)
        .expect("open DCS report form");
    assert_eq!(
        form.data_composition_templates(&app.session.db),
        vec!["ОсновнаяСхемаКомпоновкиДанных".to_string()]
    );
    rf_shell_with_page(
        &mut app,
        EntObjectPage {
            name: "ОтчетСКД".into(),
            title: "Отчёт СКД".into(),
            kind: EntItemKind::Report,
            section_title: "Отчёты".into(),
            selected_form: None,
        },
    );
    app.enterprise_shell.as_mut().unwrap().report_form = Some(form);
    let ctx = egui::Context::default();
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
    let mut out = ctx.run_pass(
        egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_enterprise_shell(&p, rect, ctx, None, false, false, 1.0);
        },
    );
    out.textures_delta.clear();
    // egui lays out a newly opened Window on the first frame and paints it on
    // the following one; run a second pass and inspect its shapes.
    let mut out2 = ctx.run_pass(
        egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_enterprise_shell(&p, rect, ctx, None, false, false, 1.0);
        },
    );
    out2.textures_delta.clear();
    fn shape_has_text(shape: &egui::Shape, needle: &str) -> bool {
        match shape {
            egui::Shape::Text(t) => t.galley.text().contains(needle),
            egui::Shape::Vec(shapes) => shapes.iter().any(|s| shape_has_text(s, needle)),
            _ => false,
        }
    }
    let has_dcs_button = out2
        .shapes
        .iter()
        .any(|cs| shape_has_text(&cs.shape, "Сформировать"));
    if !has_dcs_button {
        fn collect_texts(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::Shape::Vec(shapes) => {
                    for s in shapes {
                        collect_texts(s, out);
                    }
                }
                _ => {}
            }
        }
        let mut texts = Vec::new();
        for cs in &out2.shapes {
            collect_texts(&cs.shape, &mut texts);
        }
        panic!(
            "the DCS «Сформировать» button must be painted in the form window; texts={:?}",
            texts
        );
    }
    // The button invokes ObjectForm::run_data_composition_variant; run the
    // same action directly and verify the result table and preview.
    app.enterprise_shell
        .as_mut()
        .unwrap()
        .report_form
        .as_mut()
        .unwrap()
        .run_data_composition(&mut app.session.db)
        .expect("run DCS report from form");
    {
        let shell = app.enterprise_shell.as_ref().unwrap();
        let form = shell.report_form.as_ref().unwrap();
        let table = form.result_table.as_ref().expect("DCS result table");
        assert_eq!(table.columns, vec!["Наименование", "Цена"]);
        assert_eq!(
            table.rows,
            vec![vec!["Товар".to_string(), "42".to_string()]]
        );
    }
    assert!(app.ent_report_form_preview());
    let (title, table) = report_ui::current().expect("report preview open");
    assert!(title.contains("Отчёт СКД"), "{}", title);
    assert_eq!(table.rows[0][0], "Товар");
    report_ui::close();
    app.ent_close_report_form();
    assert!(app.enterprise_shell.as_ref().unwrap().report_form.is_none());
}

#[test]
fn report_form_window_shows_form_parameters_and_keeps_context_values() {
    use remove_1c::meta::form_layout::FormLayoutParameter;
    let mut app = rf_test_app();
    // Add a declared form parameter and open the form with a value.
    if let Some(form_meta) = app
        .session
        .db
        .config
        .objects
        .iter_mut()
        .find(|o| o.name == "ОтчетПродаж")
        .and_then(|o| o.forms.first_mut())
    {
        if let Some(layout) = form_meta.layout.as_mut() {
            layout.parameters.push(FormLayoutParameter {
                name: "Период".into(),
                title: Some("Период".into()),
                ty_hint: Some("String".into()),
            });
        }
    }
    let mut params = std::collections::BTreeMap::new();
    params.insert("Период".to_string(), Value::String("2026".into()));
    let form = remove_1c::forms::ObjectForm::open_with_parameters(
        &mut app.session.db,
        "ОтчетПродаж",
        Some("ФормаОтчета"),
        params,
    )
    .expect("open report form with parameters");
    assert_eq!(
        form.parameter("Период"),
        Some(&Value::String("2026".into()))
    );
    assert_eq!(form.parameters.len(), 1);
    rf_shell_with_page(&mut app, rf_page());
    app.enterprise_shell.as_mut().unwrap().report_form = Some(form);
    let ctx = egui::Context::default();
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
    run_pass_clear(
        &ctx,
        egui::RawInput {
            screen_rect: Some(rect),
            ..Default::default()
        },
        |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_enterprise_shell(&p, rect, ctx, None, false, false, 1.0);
        },
    );
    let shell = app.enterprise_shell.as_ref().unwrap();
    let form = shell.report_form.as_ref().expect("form stays open");
    assert_eq!(
        form.parameter("Период"),
        Some(&Value::String("2026".into()))
    );
    assert!(form.open_error.is_none(), "{:?}", form.open_error);
}

#[test]
fn report_list_preview_applies_conditional_appearance_visibility_and_text() {
    use remove_1c::forms::managed::{
        AppearanceCondition, AppearanceFormat, AppearanceItem, Comparison,
    };
    report_ui::close();
    reset_list_view_store();
    let mut app = demo_app_with_list("Заказы");
    {
        let list = app.session.list.as_mut().unwrap();
        list.model.add_appearance(
            AppearanceItem::new("Скрыть проведённые", "Скрыть проведённые")
                .with_target("Список")
                .with_condition(AppearanceCondition::new(
                    "Проведен",
                    Comparison::Eq,
                    Value::Bool(true),
                ))
                .with_format(AppearanceFormat {
                    visible: Some(false),
                    ..Default::default()
                }),
        );
        list.model.add_appearance(
            AppearanceItem::new("Номер непроведённого", "Номер непроведённого")
                .with_target("Номер")
                .with_condition(AppearanceCondition::new(
                    "Проведен",
                    Comparison::Eq,
                    Value::Bool(false),
                ))
                .with_format(AppearanceFormat {
                    text: Some("НЕ ПРОВЕДЕН".into()),
                    ..Default::default()
                }),
        );
        list.model.add_appearance(
            AppearanceItem::new("Скрыть колонку Проведен", "")
                .with_target("Проведен")
                .with_condition(AppearanceCondition::new(
                    "Проведен",
                    Comparison::Eq,
                    Value::Bool(false),
                ))
                .with_format(AppearanceFormat {
                    visible: Some(false),
                    ..Default::default()
                }),
        );
    }
    let (title, table) = app.current_report_table().expect("report table");
    assert_eq!(title, "Заказы");
    assert_eq!(table.row_count(), 1, "hidden row must not be printed");
    let model_columns = list_columns(&app.session.list.as_ref().unwrap().model);
    assert_eq!(table.columns, model_columns);
    let num_idx = table
        .columns
        .iter()
        .position(|c| c == "Номер")
        .expect("Номер column");
    let posted_idx = table
        .columns
        .iter()
        .position(|c| c == "Проведен")
        .expect("Проведен column");
    assert_eq!(table.rows[0][num_idx], "НЕ ПРОВЕДЕН");
    assert_eq!(table.rows[0][posted_idx], "", "hidden cell must be empty in print");
    reset_list_view_store();
    report_ui::close();
}

#[test]
fn shift_click_list_headers_adds_secondary_sort_keys() {
    report_ui::close();
    reset_list_view_store();
    let mut app = app_with_layout_list(
        "Заказы",
        "Реестр заказов",
        &[
            ("Номер", "Номер заказа"),
            ("Дата", "Дата заказа"),
            ("Проведен", "Проведён"),
        ],
    );
    let specs = list_column_specs(&app.session.list.as_ref().unwrap().model);
    let widths = list_column_widths(&specs, 800.0 - 16.0);
    let center = |idx: usize| {
        let mut x = 0.0;
        for w in widths.iter().take(idx) {
            x += w;
        }
        egui::pos2(x + widths[idx] / 2.0, 82.0 + 14.0)
    };
    let ctx = egui::Context::default();
    let draw = |app: &mut App, mods: egui::Modifiers, pos: egui::Pos2| {
        run_pass_clear(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(900.0, 700.0),
                )),
                events: vec![egui::Event::ModifiersChanged(mods)],
                ..Default::default()
            },
            |ctx| {
                let p = ctx.layer_painter(egui::LayerId::background());
                app.draw_doc_list(
                    &p,
                    egui::pos2(0.0, -CONTENT_Y),
                    800.0,
                    650.0,
                    Some(pos),
                    true,
                    false,
                    1.0,
                );
            },
        );
    };
    // Plain click: single sort on Номер.
    draw(&mut app, egui::Modifiers::NONE, center(0));
    assert_eq!(
        app.session.list.as_ref().unwrap().sort_keys().len(),
        1
    );
    // Shift-click on Дата appends a secondary ascending sort.
    draw(&mut app, egui::Modifiers::SHIFT, center(1));
    let keys = app.session.list.as_ref().unwrap().sort_keys();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].field, "Номер");
    assert!(keys[0].ascending);
    assert_eq!(keys[1].field, "Дата");
    assert!(keys[1].ascending);
    assert_eq!(
        app.session.list.as_ref().unwrap().sort_direction("Номер"),
        Some(true)
    );
    assert_eq!(
        app.session.list.as_ref().unwrap().sort_direction("Дата"),
        Some(true)
    );
    // Shift-click Дата again flips it to descending without dropping Номер.
    draw(&mut app, egui::Modifiers::SHIFT, center(1));
    let keys = app.session.list.as_ref().unwrap().sort_keys();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[1].field, "Дата");
    assert!(!keys[1].ascending);
    // A plain click replaces the whole sort list again.
    draw(&mut app, egui::Modifiers::NONE, center(1));
    let keys = app.session.list.as_ref().unwrap().sort_keys();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].field, "Дата");
    reset_list_view_store();
    report_ui::close();
}

#[test]
fn register_list_search_filters_rows_and_persists_per_user() {
    reset_list_view_store();
    report_ui::close();
    let mut app = w22_register_app();
    let ctx = egui::Context::default();
    let rect = register_list_search_rect(w20_base(), 800.0);
    w20_draw_register(&mut app, &ctx, Some(rect.center()), true);
    assert!(app.doc_search_focus, "clicking the register search focuses it");
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![egui::Event::Text("11.01.2026".into())],
            ..Default::default()
        },
        |ctx| app.handle_keys(ctx, 2.0),
    );
    assert_eq!(app.doc_search, "11.01.2026");
    w20_draw_register(&mut app, &ctx, None, false);
    {
        let reg = app.register_list.as_ref().unwrap();
        let rows = reg.list.filtered_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(reg.list.rows[rows[0]].date, "11.01.2026 10:00:00");
    }
    let user = app.current_user_key();
    let stored = stored_list_settings(&user, "ОстаткиТоваров").expect("register search saved");
    assert_eq!(stored.search, "11.01.2026");
    // Esc while the search has text clears it and keeps the screen open.
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![item_key_event(egui::Key::Escape, false)],
            ..Default::default()
        },
        |ctx| app.handle_keys(ctx, 3.0),
    );
    assert!(app.register_list.is_some());
    assert!(app.doc_search.is_empty());
    w20_draw_register(&mut app, &ctx, None, false);
    assert_eq!(
        app.register_list.as_ref().unwrap().list.filtered_rows(),
        vec![0, 1]
    );
    assert!(stored_list_settings(&user, "ОстаткиТоваров").is_none());
    // Second Esc closes the register list.
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![item_key_event(egui::Key::Escape, false)],
            ..Default::default()
        },
        |ctx| app.handle_keys(ctx, 4.0),
    );
    assert!(app.register_list.is_none());
    reset_list_view_store();
    report_ui::close();
}

#[test]
fn generic_item_reference_fields_and_cells_use_choice_form_dialog() {
    use remove_1c::meta::{Attribute, AttributeRole, TypeDef};
    close_choice_dialog();
    reset_legacy_search();
    reset_list_view_store();
    report_ui::close();
    let mut app = demo_app_with_list("Заказы");
    let beta = app
        .session
        .db
        .create_catalog_item("Номенклатура", "", "Бета")
        .unwrap();
    let alpha = app
        .session
        .db
        .create_catalog_item("Номенклатура", "", "Альфа")
        .unwrap();
    if let Some(obj) = app
        .session
        .db
        .config
        .objects
        .iter_mut()
        .find(|o| o.name == "Заказы")
    {
        obj.attributes.push(Attribute {
            name: "Контрагент".into(),
            synonym: "Контрагент".into(),
            ty: TypeDef::Ref {
                object: "Номенклатура".into(),
            },
            required: false,
            role: AttributeRole::Attribute,
        });
    }
    app.create_doc_gui();
    assert!(app.session.item.is_some(), "new document item open");
    app.session.item_add_row("Товары").unwrap();
    let ctx = egui::Context::default();
    let draw = |app: &mut App,
                ctx: &egui::Context,
                pointer: Option<egui::Pos2>,
                clicked: bool,
                now: f64| {
        run_pass_clear(ctx, w20_screen_input(), |ctx| {
            let p = ctx.layer_painter(egui::LayerId::background());
            app.draw_generic_item(&p, w20_base(), 800.0, pointer, clicked, now);
        });
    };
    draw(&mut app, &ctx, None, false, 1.0);
    let hits = last_choice_button_hits();
    let field_hit = hits
        .iter()
        .find(|(_, target, object)| {
            matches!(target, ChoiceTarget::Field(name) if name == "Контрагент")
                && object == "Номенклатура"
        })
        .cloned()
        .expect("field choice button");
    let cell_hit = hits
        .iter()
        .find(|(_, target, object)| {
            matches!(
                target,
                ChoiceTarget::Cell { section, row, col }
                    if section == "Товары" && *row == 0 && col == "Номенклатура"
            ) && object == "Номенклатура"
        })
        .cloned()
        .expect("cell choice button");

    // Click the field picker: dialog opens with the first row preselected.
    draw(&mut app, &ctx, Some(field_hit.0.center()), true, 2.0);
    assert!(choice_dialog_is_open());
    let info = choice_dialog_info().expect("dialog open");
    assert_eq!(info.target, ChoiceTarget::Field("Контрагент".into()));
    assert_eq!(info.object, "Номенклатура");
    assert!(!info.rows.is_empty());
    assert!(info.selected.is_some());
    // Search narrows the list live and selects the first match.
    app.choice_dialog_set_search("Альфа");
    let info = choice_dialog_info().unwrap();
    assert_eq!(info.rows.len(), 1);
    assert_eq!(info.rows[0].1, "Альфа");
    assert_eq!(info.selected.as_deref(), Some(alpha.key.as_str()));
    // The egui window draws without closing, then confirm writes a real Ref.
    run_pass_clear(&ctx, w20_screen_input(), |ctx| {
        app.draw_choice_dialog(ctx, 3.0)
    });
    assert!(choice_dialog_is_open());
    assert!(app.confirm_choice_dialog(3.5));
    assert!(!choice_dialog_is_open());
    {
        let item = app.session.item.as_ref().unwrap();
        assert_eq!(item.fields.get("Контрагент"), Some(&Value::Ref(alpha.clone())));
        assert!(item.dirty);
    }

    // Cell picker: select by key and confirm writes a Ref into the row.
    draw(&mut app, &ctx, None, false, 4.0);
    let hits = last_choice_button_hits();
    let cell_hit2 = hits
        .iter()
        .find(|(_, target, _)| {
            matches!(
                target,
                ChoiceTarget::Cell { section, row, col }
                    if section == "Товары" && *row == 0 && col == "Номенклатура"
            )
        })
        .cloned()
        .expect("cell choice button after field edit");
    let _ = cell_hit;
    draw(&mut app, &ctx, Some(cell_hit2.0.center()), true, 4.5);
    assert!(choice_dialog_is_open());
    assert_eq!(
        choice_dialog_info().unwrap().target,
        ChoiceTarget::Cell {
            section: "Товары".into(),
            row: 0,
            col: "Номенклатура".into(),
        }
    );
    assert!(app.choice_dialog_select_key(&beta.key));
    assert!(app.confirm_choice_dialog(5.0));
    {
        let item = app.session.item.as_ref().unwrap();
        assert_eq!(
            item.table_rows("Товары")[0].get("Номенклатура"),
            Some(&Value::Ref(beta.clone()))
        );
    }

    // Esc closes the dialog without changing values.
    draw(&mut app, &ctx, None, false, 6.0);
    let hits = last_choice_button_hits();
    let field_hit2 = hits
        .iter()
        .find(|(_, target, _)| {
            matches!(target, ChoiceTarget::Field(name) if name == "Контрагент")
        })
        .cloned()
        .expect("field choice button");
    draw(&mut app, &ctx, Some(field_hit2.0.center()), true, 6.5);
    assert!(choice_dialog_is_open());
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![item_key_event(egui::Key::Escape, false)],
            ..Default::default()
        },
        |ctx| app.draw_choice_dialog(ctx, 7.0),
    );
    assert!(!choice_dialog_is_open());
    assert_eq!(
        app.session
            .item
            .as_ref()
            .unwrap()
            .fields
            .get("Контрагент"),
        Some(&Value::Ref(alpha.clone()))
    );
    close_choice_dialog();
    reset_legacy_search();
    reset_list_view_store();
    report_ui::close();
}

#[test]
fn legacy_title_search_filters_and_opens_objects() {
    reset_legacy_search();
    close_choice_dialog();
    reset_list_view_store();
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::new();
    app.session.seed_gui_demo();
    app.enter_enterprise_mode();
    assert!(app.enterprise_shell.is_none());
    let ctx = egui::Context::default();
    // Ctrl+Shift+F opens the title search.
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::F,
                physical_key: Some(egui::Key::F),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers {
                    ctrl: true,
                    command: true,
                    shift: true,
                    ..Default::default()
                },
            }],
            ..Default::default()
        },
        |ctx| {
            app.handle_keys(ctx, 1.0);
        },
    );
    assert!(legacy_search_is_active());
    assert!(legacy_search_query().is_empty());
    // Typing filters and ranks the commands.
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![egui::Event::Text("ном".into())],
            ..Default::default()
        },
        |ctx| {
            app.handle_keys(ctx, 2.0);
        },
    );
    assert_eq!(legacy_search_query(), "ном");
    let hits = legacy_search_hits(&app.enterprise_commands, "ном");
    assert!(!hits.is_empty());
    assert_eq!(app.enterprise_commands[hits[0]].name, "Номенклатура");
    // Draw the popup and click the first result.
    run_pass_clear(&ctx, w20_screen_input(), |ctx| {
        let p = ctx.layer_painter(egui::LayerId::background());
        assert!(app.draw_legacy_search_popup(
            &p,
            egui::pos2(0.0, 0.0),
            800.0,
            None,
            false,
            3.0
        ));
    });
    let layout = legacy_search_layout().expect("popup layout");
    assert!(!layout.rows.is_empty());
    run_pass_clear(&ctx, w20_screen_input(), |ctx| {
        let p = ctx.layer_painter(egui::LayerId::background());
        app.draw_legacy_search_popup(
            &p,
            egui::pos2(0.0, 0.0),
            800.0,
            Some(layout.rows[0].0.center()),
            true,
            4.0,
        );
    });
    assert!(!legacy_search_is_active());
    assert_eq!(
        app.current_list_object().map(|(name, _)| name),
        Some("Номенклатура".to_string())
    );
    // Esc closes an open search without changing the open screen.
    app.begin_legacy_search();
    run_pass_clear(
        &ctx,
        egui::RawInput {
            events: vec![item_key_event(egui::Key::Escape, false)],
            ..Default::default()
        },
        |ctx| {
            app.handle_keys(ctx, 5.0);
        },
    );
    assert!(!legacy_search_is_active());
    reset_legacy_search();
    reset_list_view_store();
    report_ui::close();
}

#[test]
fn report_form_dcs_styled_preview_and_exports_use_appearance() {
    let schema_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetQuery">
      <name>НаборДанных1</name>
      <field xsi:type="DataSetFieldField"><dataPath>Наименование</dataPath><field>Наименование</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Цена</dataPath><field>Цена</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Артикул</dataPath><field>Артикул</field></field>
      <query>ВЫБРАТЬ Наименование, Цена, Артикул ИЗ Номенклатура</query>
    </dataSet>
  </dataCompositionSchema>
</SchemaFile>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:dcscor="http://v8.1c.ru/8.1/data-composition-system/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <appearance>
    <dcscor:item xsi:type="SettingsParameterValue">
      <dcscor:parameter>ЦветФона</dcscor:parameter>
      <dcscor:value xsi:type="xs:string">#F0F0F0</dcscor:value>
    </dcscor:item>
  </appearance>
  <conditionalAppearance>
    <item>
      <use>true</use>
      <selection><item><field>Цена</field></item></selection>
      <filter>
        <item xsi:type="FilterItemComparison">
          <left xsi:type="dcscor:Field">Цена</left>
          <comparisonType>GreaterOrEqual</comparisonType>
          <right xsi:type="xs:decimal">100</right>
        </item>
      </filter>
      <appearance>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>ЦветТекста</dcscor:parameter>
          <dcscor:value xsi:type="v8ui:Color">#FF0000</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>ЦветФона</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">#FFFF00</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Жирный</dcscor:parameter>
          <dcscor:value xsi:type="xs:boolean">true</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Курсив</dcscor:parameter>
          <dcscor:value xsi:type="xs:boolean">true</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>ГоризонтальноеПоложение</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">Right</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Формат</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">ЧДЦ=2</dcscor:value>
        </dcscor:item>
      </appearance>
    </item>
    <item>
      <use>true</use>
      <selection><item><field>Цена</field></item></selection>
      <filter>
        <item xsi:type="FilterItemComparison">
          <left xsi:type="dcscor:Field">Цена</left>
          <comparisonType>Less</comparisonType>
          <right xsi:type="xs:decimal">100</right>
        </item>
      </filter>
      <appearance>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Текст</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">дешево</dcscor:value>
        </dcscor:item>
      </appearance>
    </item>
    <item>
      <use>true</use>
      <selection/>
      <filter>
        <item xsi:type="FilterItemComparison">
          <left xsi:type="dcscor:Field">Наименование</left>
          <comparisonType>Equal</comparisonType>
          <right xsi:type="xs:string">Скрытая</right>
        </item>
      </filter>
      <appearance>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Видимость</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">false</dcscor:value>
        </dcscor:item>
      </appearance>
    </item>
    <item>
      <use>true</use>
      <selection><item><field>Артикул</field></item></selection>
      <filter/>
      <appearance>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Видимость</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">false</dcscor:value>
        </dcscor:item>
      </appearance>
    </item>
  </conditionalAppearance>
  <selection>
    <item xsi:type="SelectedItemField"><field>Наименование</field></item>
    <item xsi:type="SelectedItemField"><field>Цена</field></item>
    <item xsi:type="SelectedItemField"><field>Артикул</field></item>
  </selection>
</Settings>"#;
    let mut app = App::blank();
    app.mode_designer = false;
    app.session = Session::new();
    let obj = test_meta_object("ОтчетСКДСтиль", "Отчёт СКД стиль", ObjectKind::Report);
    app.session.db.config.objects.push(obj);
    app.session
        .db
        .config
        .object_extras
        .insert(
            "ОтчетСКДСтиль".into(),
            remove_1c::meta::ObjectExtras {
                dcs_templates: vec![remove_1c::meta::DcsTemplateDef {
                    guid: "eeeeeeee-0000-0000-0000-000000000021".into(),
                    name: "СхемаСоСтилем".into(),
                    synonym: "Схема со стилем".into(),
                    schema_xml: Some(schema_xml.into()),
                    settings_xml: vec![settings_xml.into()],
                }],
                ..Default::default()
            },
        );
    for (name, price, article) in [
        ("Товар", 200.0, "A-1"),
        ("Дешёвый", 60.0, "A-2"),
        ("Скрытая", 300.0, "A-3"),
    ] {
        let item = app
            .session
            .db
            .create_catalog_item("Номенклатура", "", name)
            .unwrap();
        let attrs = &mut app
            .session
            .db
            .catalog_item_mut("Номенклатура", &item.key)
            .unwrap()
            .attrs;
        attrs.insert("Цена".into(), Value::Number(price));
        attrs.insert("Артикул".into(), Value::String(article.into()));
    }
    let mut form = remove_1c::forms::ObjectForm::open(&mut app.session.db, "ОтчетСКДСтиль", None)
        .expect("open styled DCS report form");
    form.run_data_composition(&mut app.session.db)
        .expect("run styled DCS report from form");
    assert!(form.styled_result().is_some(), "styled DCS result stored");
    rf_shell_with_page(
        &mut app,
        EntObjectPage {
            name: "ОтчетСКДСтиль".into(),
            title: "Отчёт СКД стиль".into(),
            kind: EntItemKind::Report,
            section_title: "Отчёты".into(),
            selected_form: None,
        },
    );
    app.enterprise_shell.as_mut().unwrap().report_form = Some(form);

    let ctx = egui::Context::default();
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 700.0));
    let mut texts = Vec::new();
    for _ in 0..2 {
        let mut out = ctx.run_pass(
            egui::RawInput {
                screen_rect: Some(rect),
                ..Default::default()
            },
            |ctx| {
                let p = ctx.layer_painter(egui::LayerId::background());
                app.draw_enterprise_shell(&p, rect, ctx, None, false, false, 1.0);
            },
        );
        texts.clear();
        fn collect_texts(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::Shape::Vec(shapes) => {
                    for s in shapes {
                        collect_texts(s, out);
                    }
                }
                _ => {}
            }
        }
        for clipped in &out.shapes {
            collect_texts(&clipped.shape, &mut texts);
        }
        out.textures_delta.clear();
    }
    assert!(texts.iter().any(|t| t == "200.00"), "{:?}", texts);
    assert!(texts.iter().any(|t| t == "дешево"), "{:?}", texts);
    assert!(texts.iter().any(|t| t == "Сохранить HTML…"), "{:?}", texts);
    assert!(texts.iter().any(|t| t == "Сохранить CSV…"), "{:?}", texts);
    assert!(texts.iter().any(|t| t == "Сохранить XML (Excel)…"), "{:?}", texts);
    assert!(texts.iter().any(|t| t == "Открыть предпросмотр отчёта"), "{:?}", texts);
    assert!(!texts.iter().any(|t| t.contains("Артикул")), "{:?}", texts);
    assert!(!texts.iter().any(|t| t.contains("Скрытая")), "{:?}", texts);

    // The preview opened from the form shows visible rows/columns and styled texts.
    assert!(app.ent_report_form_preview());
    let (preview_title, preview_table) = report_ui::current().expect("report preview open");
    assert!(preview_title.contains("Отчёт СКД стиль"), "{}", preview_title);
    assert_eq!(preview_table.columns, vec!["Наименование", "Цена"]);
    assert!(preview_table.rows.iter().any(|row| {
        row == &vec!["Товар".to_string(), "200.00".to_string()]
    }));
    assert!(preview_table.rows.iter().any(|row| {
        row == &vec!["Дешёвый".to_string(), "дешево".to_string()]
    }));
    assert!(preview_table
        .rows
        .iter()
        .all(|row| !row.iter().any(|cell| cell == "Скрытая")));
    report_ui::close();

    // Styled export helper writes HTML/CSV/SpreadsheetML from the form result.
    let dir = std::env::temp_dir().join(format!("remove1c_w26_13_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (csv_path, html_path, xml_path) = {
        let shell = app.enterprise_shell.as_ref().unwrap();
        let form = shell.report_form.as_ref().unwrap();
        let csv_path = write_report_form_export(
            &dir,
            "Отчёт СКД стиль",
            ReportExportFormat::Csv,
            form,
        )
        .expect("styled CSV export");
        let html_path = write_report_form_export(
            &dir,
            "Отчёт СКД стиль",
            ReportExportFormat::Html,
            form,
        )
        .expect("styled HTML export");
        let xml_path = write_report_form_export(
            &dir,
            "Отчёт СКД стиль",
            ReportExportFormat::SpreadsheetXml,
            form,
        )
        .expect("styled XML export");
        (csv_path, html_path, xml_path)
    };
    let csv = std::fs::read_to_string(&csv_path).expect("read CSV");
    assert!(csv.starts_with("\u{feff}Наименование,Цена\r\n"), "{:?}", csv);
    assert!(csv.contains("Товар,200.00"), "{:?}", csv);
    assert!(csv.contains("Дешёвый,дешево"), "{:?}", csv);
    assert!(!csv.contains("Артикул"), "{:?}", csv);
    assert!(!csv.contains("Скрытая"), "{:?}", csv);
    let html = std::fs::read_to_string(&html_path).expect("read HTML");
    assert!(html.contains("color:#FF0000"), "{}", html);
    assert!(html.contains("background-color:#FFFF00"), "{}", html);
    assert!(html.contains("font-weight:bold"), "{}", html);
    assert!(html.contains("font-style:italic"), "{}", html);
    assert!(html.contains("text-align:right"), "{}", html);
    assert!(html.contains(">200.00</td>"), "{}", html);
    assert!(html.contains(">дешево</td>"), "{}", html);
    assert!(html.contains("@page"), "print layout CSS included");
    assert!(!html.contains("<th>Артикул</th>"), "{}", html);
    assert!(!html.contains("Скрытая"), "{}", html);
    let xml = std::fs::read_to_string(&xml_path).expect("read XML");
    assert!(xml.contains("ss:Color=\"#FF0000\""), "{}", xml);
    assert!(xml.contains("ss:Color=\"#FFFF00\""), "{}", xml);
    assert!(xml.contains("ss:Bold=\"1\""), "{}", xml);
    assert!(xml.contains("ss:Italic=\"1\""), "{}", xml);
    assert!(xml.contains("ss:Horizontal=\"Right\""), "{}", xml);
    assert!(xml.contains(">200.00</Data>"), "{}", xml);
    assert!(xml.contains(">дешево</Data>"), "{}", xml);
    assert!(!xml.contains("Артикул"), "{}", xml);
    assert!(!xml.contains("Скрытая"), "{}", xml);
    let _ = std::fs::remove_dir_all(&dir);
    report_ui::close();
    app.ent_close_report_form();
}
