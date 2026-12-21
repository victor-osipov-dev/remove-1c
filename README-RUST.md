# remove-1c — журнал переноса (исторический)

> **Правовая информация:** проект **remove-1c** — независимая экспериментальная реализация для работы с форматами и структурами данных 1С; не является официальным продуктом и не аффилирован с фирмой «1С». Подробнее см. [`DISCLAIMER.md`](DISCLAIMER.md).
>
> Актуальная документация: [`README.md`](README.md), [`ARCHITECTURE-RUST.md`](ARCHITECTURE-RUST.md),
> [`CHECKLIST.md`](CHECKLIST.md), [`CONFIGURATOR.md`](CONFIGURATOR.md).
> Этот файл — хронологический журнал промежуточных шагов (append-only), а не текущая карта проекта.

Архитектура и статус слоёв: [`ARCHITECTURE-RUST.md`](ARCHITECTURE-RUST.md).

Слои: `storage` (чтение `1Cv8.1CD`) → `meta` (метаданные) → `core` (данные, проведение,
регистры, транзакции) → `lang` (язык 1С) → `forms` (модель форм) → `ui` (skin + kit).
`src/app.rs` — временный слой совместимости для текущих экранов `gui.rs` и HTTP-сервера.

Проверка: `cargo test --lib`; инспектор базы: `cd1info <путь к 1Cv8.1CD> [таблица] [строк]`.

## Update: Rust GUI docList/docItem ported + shared lib refactor
- Refactor: state/logic moved to src/lib.rs (Ent/Line/DocRow/DocEdit, apply_op, state_json, fmt_money/fmt_num, now_date). Lifetime fix: need() as free fn. Headless main.rs now thin HTTP over lib. Regression smoke on new headless binary (8792): create/post => kind=docList rows=1 posted=True.
- gui.rs extended (egui 0.38): docList form (form header, white Создать x12 w77 border #B2B2B2, post icon btn x98 w30 green check, right search -400/238 + mag -162/21 + filter -131/41 + Еще -80/60, Дата|Номер header dateW=12% h28 #F2F2F2, rows pitch28 split selection #FDE68F/#FEF2C7, drawn doc icon, posted green check, date text x+36), docItem form (Провести и закрыть yellow x12 w160 h24, Записать x182 w83, Провести x286 w83, Еще -80/60; Номер top+82 / Дата top+115 separate lines pitch33, Дата focus border #FACC1F + calendar glyph; toolbar Добавить w83 + small x96 w21 + up x117 w30 + down x147 w29 (live-measured; earlier C# measurements used 84/105/135 - discrepancy noted), search -349/238, table cols 5.2/67.5/7.4/6.4/6.4/rest header h28 no vertical dividers, rows h28 selected split fill, row separator #E6E6E6, outer border), catalogList placeholder.
- Interactions wired: tabs, band links (Заказы/Номенклатура fixed rects), Создать->createDoc, post-from-list, row select, double-click row->openDoc (manual 450ms), doc buttons commit, Добавить adds line, line select. Cell keyboard editing/picker NOT yet in Rust GUI.
- Seed: REMOVE1C_SEED=1 prefills 2 demo rows for screenshots.
- Screenshots: rust_gui_doclist.png (2 rows, posted check row0, selected row1), rust_gui_docitem.png (opened via UI double-click at (200,309): title, yellow postclose, separate Номер/Дата, table 100,0/2/10/180,0). Pixels: label bands abs y277-280 + y304-313 (incl OS bar ~31) vs live relative 243-249/274-283; focus yellow #FACC1F at abs y298/321 vs live 264/293 (+OS bar).
- Craft: finding fnd_7, handoff rev16. Known deltas: egui OS title bar visible (need borderless custom caption), search placeholder centred vs left-aligned in real, catalog rows empty.
