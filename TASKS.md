# Координация работ (task board)

Этот файл — единая точка заявок на задачи. Он лежит в репозитории, поэтому состояние
видно всем, кто работает с проектом (и человеку, и любой параллельной сессии агентов).

## Правила

1. Перед началом работы: прочитать этот файл и проверить ветки на GitHub
   (`scripts/check_branches.ps1` покажет коммиты в ветках, которых нет в `main`).
2. Одна задача = один исполнитель. Задача помечается `[claimed by <ветка/агент>]`
   до начала работы. Задача без пометки — свободна, её можно брать.
3. Каждый пушит только в свою ветку (`agent-a`, `agent-b`, `victor`, ...).
   В `main` вливает только координатор после прохождения тестов.
4. Ветки короткоживущие: сделанное вливается часто, чтобы не расходиться.
5. Области по умолчанию:
   - параллельная сессия пользователя (`victor`) — конфигуратор/query/forms backend;
   - VM-агенты (`agent-a`, `agent-b`) — 1CD/storage, GUI, метаданные, сравнительные измерения в эталонной среде 1С.
   При пересечении — договариваться здесь.
6. Перед мержем: `cargo test --lib` зелёный, затем merge в `main` и пуш.

## Приоритеты (обновлено 20.12.2026)

**Основное направление — поддержка различных конфигураций и форматов 1С в прикладной среде с ориентацией на заявленные механизмы совместимости.**
Конфигуратор — вторичный приоритет (инструмент для программистов/сопровождающих) и не блокирует прикладную среду. Подробно: [`ROADMAP.md`](ROADMAP.md).

Очередь главных задач:
1. Загрузка различных конфигураций и форматов: метаданные (2207/2207 УАТ, 2702 БП), таблицы/строки, `.cf`, 1CD.
2. Исполнение прикладной логики: общие модули, менеджеры/объекты/регистры, запросы/СКД, проведение, учётные ядра.
3. Прикладная среда: управляемые формы, отчёты/обработки, печать, права/RLS, рабочие места.
4. Конфигуратор — по остаточному принципу.

## Свободно сейчас

Задачи ниже не заняты — берите любую и помечайте `[claimed by <ветка/агент>]` под себя.

- [x] W15c-raw `src/core/raw_store.rs`, `src/core/persist.rs`, `src/meta/loader.rs` — raw-store для 1CD: при загрузке `1Cv8.1CD` все таблицы `DBSCHEMA` с непустыми строками декодируются в `RawTableStore` (`raw_tables_from_cd1`: ссылки/бинарники/даты/версии/`NT`/`I`-blob, `VT*`-префиксы, пустые таблицы не материализуются). `[done; влито в main]`
- [ ] W15c (остальное) — общие формы class 4/13, `posting`/`number_auto`, типизированный импорт строк новых видов.
- [ ] W19+ (остальное) — динамические списки с отборами/настройками/условным оформлением, декодирование RLS из CONFIG и RLS в GUI/формах/BSL, отчёты/обработки/СКД-объекты, сервер/сеансы, полная MXL-совместимость (картинки/числовые форматы/выгрузка); конфигуратор — по остаточному принципу.

## Сделано в последних волнах

- [x] W1 `src/meta/loader.rs` — извлечение и привязка модулей объектов из CONFIG (выполнено: 1506 объектов с модулями на выгрузке БП 3.0.111). `[done by modules-loader]`
- [x] W2 `src/meta/rights.rs` — `RightsManager` из прав ролей `Configuration.object_extras` (выполнено, 6 тестов). `[done by rights-manager]`
- [x] W3 `src/apply_config.rs`, `src/designer/model.rs`, `src/api.rs`, `src/core/*` — сквозной сценарий собственной конфигурации (выполнено, интеграционный тест). `[done by custom-config-flow]`
- [x] W4 `src/lang/*` — расширение BSL stdlib (выполнено, 9 тестов). `[done by lang-stdlib]`
- [x] W5 `src/report/mod.rs` — экспорт отчётов HTML/CSV (выполнено, 8 тестов). `[done by report-export]`
- [x] W6 `UI_STUBS.md` — актуализация аудита интерфейса (выполнено). `[done by ui-audit]`
- [x] W8 `src/meta/config_headers.rs` + `loader.rs` — структурные декодеры CONFIG и golden-фикстуры (выполнено, реальные цифры БП сохранены).
- [x] W9 `src/bin/gui/report_ui.rs`, `enterprise.rs`, `app_ui.rs`, `gui.rs` — предпросмотр/экспорт CSV/HTML списков и P1-исправления предприятия (выполнено, +7 GUI-тестов).
- [x] W10 `designer_ui.rs`, `designer_skin.rs`, `designer_*.rs` — P1/P2-доработки конфигуратора (выполнено, +3 GUI-теста; конфигуратор далее вторичен).
- [x] W7-core `src/meta/rights.rs`, `src/designer/model.rs`, `src/apply_config.rs`, `src/core/db.rs`, `src/forms/runtime.rs`, `src/api.rs` — роли/пользователи в модели/проекте, `RightsManager` в `Db`, `Session::login`, проверки `Чтение/Добавление/Изменение/Удаление/Проведение` (выполнено; `cargo test --lib` — 803 passed, `cargo check --bins` — ок). `[done by w7-core]`
- [x] W7-GUI `src/bin/gui/enterprise*.rs`, `src/bin/gui/tests.rs` — вход по смоделированным пользователям, ошибки входа, смена пользователя, отказы по правам в предприятии (выполнено, +6 GUI-тестов; `cargo test --bin gui` — 83 passed). `[done by w7-gui]`
- [x] W11 `src/lang/*`, `src/bin/bp_audit.rs`, `Cargo.toml` — аудит и совместимость BSL реальных модулей БП 3.0.111: парсинг 1874 → **3916/3939 (99.42%)**, модули форм **2433/2433 (100%)**, +API платформы и 11 тестов (`cargo test --lib` — 814 passed). `[done by bp-lang]`
- [x] UATPro-аудит (read-only) — «Управление автотранспортом Проф» 2.2.31.1: отчёт [`docs/UATPRO_2.2_AUDIT.md`](docs/UATPRO_2.2_AUDIT.md) (`.dt`/`.cf`, 2207 объектов, 274 подсистемы, 33 210 строк). `[done by uatpro-audit]`
- [x] W12 `src/core/raw_store.rs`, `src/core/dt_load.rs`, `src/core/db.rs`, `src/api.rs`, `src/bin/dt_info.rs` — хранилище **всех** таблиц/строк `.dt` (`RawTableStore` в `Db` через `Arc`); факт: порядок `DataBase` в BP/UAT — DFS (аудит-гипотеза не подтвердилась); УАТ 4105 таблиц схемы / 1202 с данными / 33 210 строк, БП 7833 / 2182 / 162 942; `cargo test --lib` — 840 passed. `[done by raw-store]`
- [x] W13 `src/meta/loader.rs`, `src/meta/config_headers.rs` — полный `Params`-маппинг (UAT 1806, БП 3264 основных), class code BP/UAT, подсистемы 274/35/18 (УАТ, class 22) и 583/49/20 (БП), константы/InfoReg/каталоги/AccumReg/Task/Report/DataProcessor; УАТ **2183** объекта и 1782 плана, БП **4062** объекта (2702 + 511 констант + 567 отчётов + 282 обработки) и 3213 планов, 2642 формы / 2433 модуля форм сохранены; `cargo test --lib` — 838 passed. `[done by uat-metadata]`
- [x] W14 `src/storage/cf.rs`, `src/storage/mod.rs` — читатель `.cf` (legacy 32-бит + 64-битный контейнер, цепочки TOC/данных, legacy-only); UAT `.cf` — 20 992 элемента, 255,9 МБ сжатых / 737,7 МБ распакованных, ~6 с потоковой распаковки, пик ~44 МБ; `cargo test --lib` — 833 passed. `[done by cf-reader]`
- [x] W15a `src/meta/loader.rs` — `load_configuration_from_cf`/`load_cf_plans`/`load_cf_entries`, `Session::open_cf`, распознавание `.cf` в GUI/startup; УАТ `.cf` совпадает с `.dt` W13 (2183 объекта, 2003 формы, 274 подсистемы, права 1540/6141/19677) кроме schema-backed `number_length`/`periodic`; 6,2 с, пик ~1,16 ГБ. `[done by cf-load]`
- [x] W15b `meta/mod.rs`, `loader.rs` и сопутствующие — 9 новых `ObjectKind` (`ChartOfAccounts`, `ChartOfCharacteristicTypes`, `ChartOfCalculationTypes`, `AccountingRegister`, `CalculationRegister`, `ExchangePlan`, `FilterCriterion`, `Sequence`, `ExternalDataSource`), классификация обеих нумераций; УАТ **2212** объекта (2207+5 ExternalDataSource), 2023 формы/1819 модулей форм, права 1557/6213/19944; БП **4113** (4062+51), 2681 форма/2463 модуля форм, права 3041/8841/39025; `.cf` = `.dt` (0 не-schema отличий); `cargo test --lib` — 846 passed, `--bin gui` — 83 passed. `[done by w15b]`
- [x] W16-A `src/meta/*`, `src/core/db.rs`, `src/lang/*`, `src/bin/bp_audit.rs` — общие модули: `CommonModule` + `Configuration.common_modules` (УАТ 1145/1121/1119 parsed, БП 2406/2393/2383), вызовы из BSL, API по частотности, `bp_audit --common-only`; `cargo test --lib` — 858 passed. `[done by w16a]`
- [x] W16-B `src/forms/*`, `src/bin/gui/*` — layout-формы предприятия: все кнопки/группы/панели, клики → обработчики модуля формы/штатные действия, permission-проверки, команды списков, страницы отчётов/обработок; `cargo test --bin gui` — 87 passed. `[done by w16b]`
- [x] W16-C `src/query/*`, `src/report/*` — запросы к `raw_tables` (`Reference53`, `VT57`, `Document56.VT57`, `raw.*`), `Report::from_query`, СКД/экспорт поверх raw; query 88, report 41, lib 850 passed. `[done by w16c]`
- [x] W16-D `meta/mod.rs`, `core/dt_load.rs`, `query/exec.rs` — `ObjectTableMapping` (УАТ 1803, БП 3257 маппингов, поля→`FldNNN`, ТЧ), 1С-префиксы видов в запросах (`РегистрБухгалтерии.X`, `ПланСчетов.X`, `Документ.X.Товары`), виртуальные таблицы `Остатки/Обороты/ОстаткиИОбороты` (бух/расчёт), `ГраницыПоследовательности`; реальные запросы к БП `AccRg30289` работают. `[done by w16d]`
- [x] W16-F `src/lang/*`, `bp_audit` — API платформы: `ЗначениеВСтрокуВнутр/ИзСтрокиВнутр`, XML-типы, `ПредставлениеПериода`/границы, сообщения пользователю, блокировки (`core::locks`), `Файл`/`НайтиФайлы`/копирование/удаление, модельные формы/макеты, `ПараметрыСеанса`, `Метаданные.Подсистемы/ОпределяемыеТипы`/коллекции, хранилища настроек; `bp_audit --smoke` (УАТ 37/40 простых, 25/40 weight≥2); +16 тестов; lib 880 passed. `[done by w16f]`
- [x] W17-A `src/meta/mod.rs`, `src/meta/loader.rs`, `src/lang/*`, `src/bin/bp_audit.rs` — менеджерские модули (`ObjectExtras.manager_module`/`record_set_module`, ресурсы `<guid>.N`), вызовы `Справочники.X.Метод()`/`РегистрыСведений.X.Метод()` и всех видов; УАТ 917/82, БП 2348/224 объекта; API `ПодставитьПараметрыВСтроку`, `СтрокаСЧислом`, XDTO/XML, `ДанныеФормыВЗначение`, `ПолучитьФайл` и др.; `bp_audit --smoke` УАТ 249/300 (83%), БП 148/150 (98,7%); +5 тестов. `[done by w17a]`
- [x] W17-B `src/meta/form_layout.rs`, `src/forms/*`, `src/bin/gui/*` — богатое декодирование managed-форм (реквизиты/команды/параметры/все виды элементов/пути данных/события): УАТ 204 273 элемента/18 576 реквизитов/7 007 команд/14 093 события; БП 418 025/76 345/32 984/42 209; рендер групп/страниц/полей/чекбоксов/таблиц/кнопок; GUI 88 passed, forms 92. `[done by w17b]`
- [x] W17-C `src/query/*`, `src/report/*` — `|`/многострочность, `ВЫБОР КОГДА`, `ЕСТЬNULL/COALESCE`, `ВЫРАЗИТЬ`, `ЗНАЧЕНИЕ`, функции, DISTINCT-агрегаты, пакеты/`ПОМЕСТИТЬ`/ВТ/`УНИЧТОЖИТЬ`, `ВЫБРАТЬ РАЗРЕШЕННЫЕ`, разбор `ИТОГИ`/`ИНДЕКСИРОВАТЬ`, условие/`ОборотыДтКт`/`ДвиженияССубконто`; аудит УАТ запросов 36/74→64/74; СКД вычисляемые поля; query 102 passed, report 43. `[done by w17c]`
- [x] W18-MXL `src/meta/mxl.rs`, `src/meta/mod.rs`, `src/meta/loader.rs`, `src/lang/interp.rs` — декодер реальных MXL/MOXCEL-макетов (строки/ячейки всех наблюдаемых типов, именованные области, `[Параметры]`, локализация, рендер текст/HTML/`ReportTable`), загрузка `Configuration.templates` (`PrintTemplateDef`) в `.dt`/`.cf`/1CD-путях; УАТ **339/339** макетов, 29 892 строки, 260 050 ячеек, 2 912 областей, 96 с параметрами; BSL `ПолучитьМакет`/`ПолучитьОбщийМакет`/`ПолучитьОбласть`/`Параметры`/`ПолучитьТекст`, `ТабличныйДокумент.Вывести/Показать/Записать`; реальный прогон на УАТ `.cf` (`ПФ_MXL_ЭСМ2`, «Лицевая»); +5 тестов `meta::mxl`, +1 loader, +3 `tests_platform_api`. `[done]`
- [x] W18-GUI `src/forms/runtime.rs`, `src/api.rs`, `src/bin/gui.rs`, `src/bin/gui/app_lifecycle.rs`, `src/bin/gui/enterprise.rs`, `src/bin/gui/tests.rs` — таблицы внутри групп форм интерактивны (редактирование ячеек, «Добавить», «×» с проверкой прав `Insert/Update/Delete`, окно 5 строк + колесо мыши/сохранение смещения); `ItemForm::run_change_handlers` + `Session::item_run_change_handlers` для `ПриИзменении`/`ПриИзмененииСтроки` полей/чекбоксов/ячеек ТЧ с тостом ошибок; Ctrl+P открывает предпросмотр печати списка/формы (ТЧ или реквизиты); +5 GUI-тестов. `[done]`
- [x] W19-A `src/meta/mxl.rs` — форматы/шрифты/палитра/цвета/границы/выравнивание, объединения (`MxlTemplate.merges`, `merge_at`), ширины/высоты, HTML с `rowspan`/`colspan` и CSS; УАТ 374/374 MOXCEL-ресурсов (43 531 строка, 318 135 ячеек, 3 284 области), 24 325 форматов, 1 483 шрифта, 13 472 объединения; 11 тестов `meta::mxl`. `[done]`
- [x] W19-B `src/forms/*`, `src/meta/form_layout.rs`, `src/bin/gui/*` — `ListColumn`, `FormModel.list_columns`/`dynamic_list`, мульти-сортировка в `ListForm`/`RegisterListForm`/`ChoiceForm`, колонки и заголовки layout в GUI/отчётах/CSV/HTML, сортировка по клику; УАТ 587 list-форм, 574 с колонками (3 670), 578 ДС (570 с колонками); forms 96, GUI 95. `[done]`
- [x] W19-C `src/meta/rights.rs`, `src/core/db.rs`, `src/api.rs`, `src/query/exec.rs`, `src/designer/model.rs`, `src/apply_config.rs` — PBKDF2-HMAC-SHA256 (10 000 итераций) и соли, `User`/`RightsManager`/`Db`/`Session::login_with_password`, сохранение хешей в `project.txt`/`apply_config`; RLS-модель `RowRestriction`, язык предикатов, fail-closed фильтрация в `query::execute`, API `Db::row_allowed`/`visible_*`; факты по УАТ: 300 ролей, 263 с правами, 159 ресурсов с 2 570 RLS-выражениями (автодекодирование из CONFIG — следующая задача). `[done]`
- [x] W19-D `src/core/persist.rs`, `src/meta/loader.rs` — реальные 1CD: `expect_text_or_number` (числовые `_NUMBER`/`_CODE`), `push_loaded_document` (без исполнения модулей при импорте), `derive_cd1_object_tables` (маппинги 1C-имён для 1CD); `1C-tur` (49 таблиц/1 028 строк, 44 справочника, 26 документов, 25 маппингов) и учебная база (16/485, 2 MXL, 12/4, 11) грузятся. Классификация старых номеров классов: 15/16/18/19/20/21/24–29/32–37/39/45–47/51–57 по форме заголовка; ЗУП 3.1.40.24 — 3 371 объект (cf=dt), 789 форм, 2 427 MXL; УПП 1.3.290.1 — 3 932 (cf)/3 934 (dt) объекта, 1 807 форм, 9 876 MXL (9 874 декодированы). `[done]`
- [x] W20-COM/query/1CD (main) — проверена COM-лицензия (работает из 32-битного PowerShell; `tools/com_oracle.ps1`); сверены запросы `1C-tur` (14 количеств + все 12 строк `Продажи` + `СчетДт.Код`) и учебной базы с реальной 1С. В `query/exec.rs`: точечные ссылки `Поле.Реквизит` (typed/mapped, алиасы таблиц), стандартные имена полей регистров (`СчетДт/СчетКт/СубконтоДтN/СубконтоКтN/НомерСтроки`, `ВидРасчета/ПериодДействия*/Сторно`) с сырыми алиасами, типизированный `Регистратор` через индекс ID документов; `query` 94 passed (2 ignored). В `core/persist.rs`/`meta/loader.rs`: загрузка перечислений `EnumN`, `any_refs` для `TypeDef::Any`, колонки `_FldN_RRREF`; учебная база: enum-поля (`ДеньНедели`, `ВремяНачала`, `СтатусУченика`) заполнены. `persist` 38 passed. `[done]`
- [x] W20-A `src/meta/config_headers.rs`, `src/meta/rights.rs`, `src/meta/loader.rs`, `src/meta/mod.rs` — декодирование RLS из CONFIG-ролей: `RoleRightsRestriction`, `RoleRlsTemplate`, `RoleRightsFile.{restrictions,templates}`, `rls_template_refs`, доставка в `ObjectExtras.row_restrictions` → `Role.restrictions`. УАТ: 299 файлов ролей, 160 ролей с RLS, 1689 пар роль/объект, 2609 непустых выражений (после дедупликации 1722 ограничения), 159 ролей с шаблонами/18 сигнатур; ЗУП: 507 ролей, 310 с RLS, 2126 пар, 3568 ограничений. Все выражения 1С-языка/шаблоны не парсятся текущим `CompiledRestriction` → fail-closed; шаблоны не разворачиваются. `[done]`
- [x] W20-B `src/forms/*`, `src/bin/gui/*` — `CompareOp::{StartsWith,More,MoreEq,Less,LessEq}` со смешанными типами и пустыми значениями; `ListSettings { filters, sorts, hidden_columns, column_order, search, quick_filter }`, `settings/apply_settings/reset_settings/all_columns/remove_filter/field_value` в `ListForm`/`RegisterListForm`/`ChoiceForm`; GUI-панель «Отбор и настройки списка» (конструктор условий, удаление, сброс, скрытие/порядок колонок, live-применение, сохранение per-user/object в памяти). Ограничения: без условного оформления, AND-only, настройки не пишутся на диск. forms 100, GUI +4 (99). `[done]`
- [x] W20-C `src/lang/*`, `src/bin/bp_audit.rs` — исправлены `ВызватьИсключение(Текст, Категория, ...)` (AST `Raise(Vec<Expr>)`, вычисление всех аргументов), маркер `КатегорияОшибки`, запятая-разделитель перед дробным `30.4`; опция `bp_audit --parse-file`; синтетические тесты. Итог: ЗУП 3.1.40 — **3578/3592** (99.61%, 14 ошибок; объектовые 988/993, формы 742/742, общие 1848/1857); УПП 1.3 — **3817/3839** (99.43%, 22 ошибки; объектовые+формы 2691/2708, общие 1127/1131; после фикса лексера проверен проблемный модуль `ПроведениеРасчетов` — 172 функции parsed ok; полный e2e УПП после фикса не завершился из-за памяти). Все оставшиеся ошибки — обрывы/бинарный мусор в текстах модулей из загрузчика `.cf`, не синтаксис BSL. `[done]`
- [x] W21-A `src/meta/rights.rs`, `src/core/db.rs`, `src/query/exec.rs`, `src/api.rs` — RLS-язык: `ГДЕ`/`WHERE`, `&Параметры` (и `.Поле`), `В (&Параметр)`, комментарии, литералы/даты; `RlsTemplate` + `expand_rls_expression` (простые `#Если`/`#Шаблон`, fail-closed); `Db`/`Session` session parameters и RLS templates; запросы и `row_allowed` используют контекст. УАТ: 1722 ограничения после дедупликации, 288 уникальных выражений, исполним 1 (`ГДЕ ЛОЖЬ`), 1721 — шаблонные скрипты БСП, остаются fail-closed; шаблоны из загрузчика автоматически в `Db` не прокинуты. `[done]`
- [x] W21-B `src/meta/loader.rs` — `module_container_payloads` переведён на `CfReader` (TOC, именованные потоки `info`/`text`, цепочки, обрезка до logical size); stale-padding больше не попадает в BSL и пустые BOM-модули не «сочиняются». ЗУП: 3518/3518 (100%, 0 ошибок), УПП: 4490/4490 (100%, 0 ошибок); синтетические тесты `module_container_*`. `[done]`
- [x] W21-C `src/meta/form_layout.rs`, `src/forms/managed.rs`, `src/forms/mod.rs`, `src/bin/gui.rs`, `src/bin/gui/enterprise.rs`, `src/bin/gui/tests.rs` — парсинг base64 XML `conditionalAppearance` из `top[3]` layout: селекторы, `And/Or/Not`, сравнения (включая `В списке`/`Не заполнено`/поле-с-полем), шрифты, `use=false`; `FormModel.appearance` и применение к полям/таблицам форм и строкам/ячейкам списков (цвета, фон, видимость, `Текст`). УАТ: 2868 layout, 161 форма, 566 правил (558 включённых). `[done]`
- [x] W21-M (main) `src/core/persist.rs` — загрузка табличных частей справочников из `Configuration.object_tables` (`resolve_file_table`, `resolve_raw_column`, поддержка enum/составных колонок); проверено на `1C-tur` (`Сотрудники.ТрудоваяДеятельность`) и учебной базе (`Группы.Расписание`); +2 теста, persist 39 passed; README дополнен `tools/com_oracle.ps1`. `[done]`
- [x] W22-A `src/forms/*`, `src/bin/gui.rs`, `src/bin/gui/enterprise.rs`, `src/bin/gui/tests.rs` — `ListSettingsStore` (текстовый формат, атомарная запись, fail-safe, per-user/object, `%APPDATA%\remove-1c\list-settings.txt`, env/override для тестов); настройки сохраняются между перезапусками, сброс сохраняется; условное оформление регистровых списков и форм выбора (`draw_choice_form_view`); forms 107, GUI 107. `[done]`
- [x] W22-B `src/query/parser.rs`, `src/query/exec.rs`, `src/query/tests.rs` — сверка с реальной 1С через COM на `1C-tur` и учебной базе; исправлены `ВЫБРАТЬ` без `ИЗ`, `МИН/МАКС`, `ПРЕДСТАВЛЕНИЕ`, `ЗНАЧЕНИЕ`, `ПОДОБНО`, даты, NULL/Неопределено/агрегаты/JOIN, `ИТОГИ`, поля/оборот/сворачивание регистра бухгалтерии, порядок колонок виртуальных таблиц сведений, типизированные перечисления, `НомерСтроки` ТЧ; query 105 passed (2 ignored). Остаточные расхождения: загрузчик (`NULL`/`Неопределено`, знак движений накопления), форматирование деления, часть колонок `*`/сворачивание субконто. `[done]`
- [x] W22-C `src/lang/interp.rs`, `src/lang/tests_platform_api.rs` — JSON/XML чтение-запись, `ТипУзлаXML`, `ФорматированнаяСтрока`/`КонструкторФорматнойСтроки`, `ГенераторСлучайныхЧисел`, Base64/Hex/URL, `РеквизитФормыВЗначение`/`ЗначениеВРеквизитФормы`, `ХранилищеЗначения.Получить`, `ДвоичныеДанные`; `lang::` 139 passed. Ограничения: СКД/`ПостроительОтчета` маркеры, `ПостроительDOM`/потоки/сжатие не реализованы, JSON/XML упрощены. `[done]`
- [x] W22-M (main) `src/core/persist.rs` — `save_catalog_tabular` (изменение/добавление/удаление строк табличных частей справочников в 1CD), `text_or_number_cd1` (числовые `_NUMBER`/`_CODE` по типу колонки); проверено на `1C-tur`; persist 40 passed. `[done]`
- [x] **Проверка W22**: `cargo test --lib` — **990 passed, 0 failed, 8 ignored**; `cargo test --bin gui` — **107 passed, 0 failed**; `cargo check --bins` — ок.
- [x] **Проверка W21**: `cargo test --lib` — **970 passed, 0 failed, 8 ignored**; `cargo test --bin gui` — **103 passed, 0 failed**; `cargo check --bins` — ок.
- [x] **Проверка W20**: `cargo test --lib` — **956 passed, 0 failed, 8 ignored**; `cargo test --bin gui` — **99 passed, 0 failed**; `cargo check --bins` — ок.
- [x] **Проверка W19**: `cargo test --lib` — **942 passed, 0 failed, 8 ignored**; `cargo test --bin gui` — **95 passed, 0 failed**; `cargo check --bins` — ок.
- [x] **Проверка W18**: `cargo test --lib` — **917 passed, 0 failed, 8 ignored**; `cargo test --bin gui` — **93 passed, 0 failed**; `cargo check --bins` — ок.
- [x] **Проверка W17**: `cargo test --lib` — **898 passed, 8 ignored**; `cargo test --bin gui` — **88 passed**; `cargo check --bins` — ок.
- [x] W18-учётные-регистры `src/core/db.rs`, `src/lang/interp.rs`, `src/query/exec.rs` — типизированные записи учётных регистров в `Db` (`AccountingEntry`, запись/чтение, права, журнал), BSL `РегистрыБухгалтерии.X.СоздатьМенеджерЗаписи/СоздатьНаборЗаписей/Выбрать/Получить`, прямые запросы по typed-записям; локальный `cargo test --lib` — 896 passed, 0 failed, 6 ignored (Linux, без GUI-модуля). `[done by w18-accounting-register]`
- [x] W18-проведение `src/core/db.rs`, `src/core/migration.rs`, `src/designer/model.rs`, `src/apply_config.rs`, `src/core/snapshot.rs` — `posting_rule` для учётных регистров (`Период`/`СчетДт`/`СчетКт`/`СубконтоДт`/`СубконтоКт` из строки ТЧ или через карты правила), запись и отмена записей при проведении/отмене, поддержка целей-учётных регистров в модели и применении конфигурации, миграции и снимках данных; тесты `posting_writes_accounting_entries_and_unpost_removes_them`, `accounting_register_posting_rule_round_trip_and_posting`, snapshot round-trip; локальный `cargo test --lib` — 898 passed, 0 failed, 6 ignored. `[done by w18-accounting-register]`
- [x] W18-.dt `src/core/dt_load.rs` — загрузка строк учётных регистров из `.dt` в typed `Db.accounting_registers`: `derive_dt_tables` покрывает `AccountingRegister` (`AccRg`) и таблицы планов счетов/ПВХ/ПВР (ссылки по коду), поля `FldNNN`/`FldNNNDt`/`FldNNNCt`; `build_dt_db` читает `Period`/`Recorder`/`LineNo` (автономер при отсутствии), пропускает `Active = Ложь`, `AccountDt`/`AccountCt` с алиасами, субконто `ValueDt1..N`/`ValueCt1..N` (и одиночные алиасы), пары ресурсов `...Dt`/`...Ct` (ненулевая сторона), измерения/ресурсы по явным ролям; ссылки счетов/регистраторов разрешаются через карты ID→ключ. Тесты `loads_accounting_register_entries`, `loads_real_accounting_register_layout_into_typed_entries`, `derives_accounting_register_dt_tables_with_resource_pairs`; локальный `cargo test --lib` — 901 passed, 0 failed, 6 ignored. `[done by w18-accounting-register]`

## Старые заявки (свободны)

- [ ] `src/api.rs`, `src/main.rs` — preview применения конфигурации через Session/HTTP.
- [ ] `src/bin/gui.rs` — создание/удаление объектов метаданных в конфигураторе.
- [ ] `src/storage/cd1.rs`, `src/core/persist.rs` — создание недостающих таблиц регистров при сохранении.

## История задач (влечено в main)

- [~] `src/storage/deflate.rs`, `src/storage/dt.rs` (новый файл), `src/meta/loader.rs`, `src/bin/dt_info.rs` + CHECKLIST «storage»/«meta»: потоковый raw-DEFLATE (`Inflater`), чтение `.dt`-выгрузок базы (сигнатура, файловые хранилища `Config`/`Params`, `DBSchema` из секции `DataBase`, потоковое чтение строк таблиц данных) и загрузка конфигурации из `.dt` (`load_configuration_from_dt`).
- [~] `src/core/dt_load.rs` (новый файл), `src/meta/loader.rs` (`load_dt_database`) + CHECKLIST «meta»: отображение `.dt`-таблиц на справочники/документы (`derive_dt_tables`), загрузка строк в `core::Db` (`build_dt_db`: элементы справочников, документы, реквизиты, ссылки по картам ID→ключ).

- `victor`: модель конфигурации, роли/сеансы/расширения/миграция/СКД/журнал/блокировки/проверка синтаксиса. Альтернативная модель конфигурации заменена нашей (`src/designer/model.rs`).
- [~] `src/core/migration.rs` (новый файл) + backlog п.5 «Обновить конфигурацию базы данных»: план и применение миграции схемы `core::Db` к целевой конфигурации (подтверждение/отказ при потере данных). (движок готов; кнопка и диалог в GUI — свободно)
- [ ] `src/ui/*` — аудит интерфейса по эталонным снимкам и метрикам (текст, обрезка, отступы).
- [ ] `src/ui/designer_skin.rs`, визуальная часть `gui.rs` (иконки, геометрия конфигуратора) — свободно.
- [ ] `src/apply_config.rs` (применение ConfigModel к Db + enterprise-сессия).
- [~] `src/lang/check.rs` (новый файл) + backlog п.7 «проверка синтаксиса модулей» и CHECKLIST «Клиент/серверный контекст»: структурированные диагностики (строка/колонка/сообщение), привязка к обработчику, проверка серверных конструкций в `&НаКлиенте`-процедурах.
- [~] `src/lang/ast.rs`, `src/lang/parser.rs`, `src/lang/interp.rs` + CHECKLIST «Клиент/серверный контекст»: директивы процедур (`RoutineDirective`) сохраняются в AST; вызов серверной процедуры из клиентской меняет контекст и восстанавливает его, вызов клиентской из серверной — ошибка.
- [~] `src/lang/debug.rs` (новый файл) + CHECKLIST «Отладчик языка»: модель отладчика (точки останова с условиями, StepInto/StepOver/StepOut, стек вызовов, снимок паузы, команды UI).
- [~] `src/lang/ast.rs`, `src/lang/parser.rs`, `src/lang/interp.rs` + CHECKLIST «Отладчик языка»: позиции операторов в AST и трассировка исполнения (`DebugTrace`: строка, процедура, глубина, локальные переменные) для пошагового просмотра.
- [~] `src/lang/ast.rs`, `src/lang/parser.rs`, `src/lang/interp.rs` + CHECKLIST «Клиент/серверный контекст, асинхронность»: `Асинх`-маркер процедур/функций в AST и выражение `Ждать` (синхронная модель исполнения).
- [~] `src/lang/interp.rs`, `src/lang/tests_stdlib.rs` + CHECKLIST «Полная стандартная библиотека»: XMLСтрока/XMLЗначение, ЧислоПрописью, Дата(Год, Месяц, День, ...).
- [~] `src/meta/external.rs`, `src/query/external.rs` (новые файлы) + CHECKLIST «COM-соединение, внешние источники данных»: схема внешних источников (COM/ODBC/HTTP), таблицы/поля, загрузка строк и запросы через СКД.
- [~] `src/core/locks.rs` (новый файл) + CHECKLIST «Блокировки, журнал регистрации, последовательности»: менеджер управляемых блокировок (общие/исключительные, объект/запись, иерархия, владельцы).
- [~] `src/core/eventlog.rs` (новый файл) + CHECKLIST «Блокировки, журнал регистрации, последовательности»: журнал регистрации (уровни, сеанс, объект, данные, комментарий; кольцевой буфер и фильтры).
- [~] `src/core/sequences.rs` (новый файл) + CHECKLIST «Блокировки, журнал регистрации, последовательности»: последовательности (регистрация документов, границы по периоду и измерениям).
- [~] `src/query/dcs.rs` (новый файл) + CHECKLIST «Конструктор запросов и СКД»: базовая СКД (набор данных-запрос, поля, отбор, порядок, группировки, агрегаты, итоги, вычисляемые поля, вложенные группировки с подытогами).
- [~] `src/query/builder.rs` (новый файл) + CHECKLIST «Конструктор запросов и СКД»: программный построитель запросов (поля/псевдонимы, источник, соединения, ГДЕ, группировка, ИМЕЮЩИЕ, порядок).
- [~] `src/meta/rights.rs` (новый файл) + CHECKLIST «Роли, права, пользователи»: роли, права объектов/глобальные, пользователи, эффективные права.
- [~] `src/meta/extension.rs` (новый файл) + CHECKLIST «Расширения конфигурации»: модель расширений (объекты, переопределение модулей/реквизитов/ТЧ/форм, порядок применения).
- [~] `src/core/sessions.rs` (новый файл) + CHECKLIST «Кластер, аутентификация, сеансы, права»: сеансы (открытие/закрытие, лимит, активность) и проверка прав через роли.
- [~] `src/report/mod.rs` (новый файл) + CHECKLIST «Отчёты и печатные формы»: печатный шаблон (области, `{{параметры}}`, повтор строк) и отчёт поверх СКД.
- [~] `src/core/db.rs` (интеграция) + CHECKLIST «Блокировки, журнал регистрации, последовательности»: журнал регистрации пишется движком данных (запись/проведение/отмена/удаление, контекст сеанса).
- [~] `src/forms/managed.rs` (новый файл) + CHECKLIST «Управляемые формы целиком»: группы/страницы элементов, условное оформление (условия, слияние форматов, видимость) и расширения форм (атрибуты/элементы/команды, переопределение событий и заголовков, атомарное применение).
- [~] `src/lang/interp.rs` + `src/lang/tests_stdlib.rs` + CHECKLIST «Полная стандартная библиотека и классы платформы»: СтрПолучитьСтроку, СтрЧислоВхождений, СтрНачинаетсяС, СтрЗаканчиваетсяНа.

## Configurator backlog

Цель: через конфигуратор вести пользовательскую конфигурацию и запускать её.
Состояние и архитектура: [`CONFIGURATOR.md`](CONFIGURATOR.md).

1. [x] Модель конфигурации с правкой + сохранение/загрузка в собственный формат (`src/designer/model.rs`)
2. [x] Дерево конфигуратора из реальной конфигурации + панель свойств
3. [x] Редакторы: свойства объекта, реквизиты и типы, табличные части, формы, модули (правки в модель)
4. [x] Проект: открыть/создать/сохранить конфигурацию, недавние проекты
5. [x] Применение конфигурации к базе (merge/full, миграция схемы `core::Db`)
6. [x] Запуск предприятия из конфигуратора с пользовательской конфигурацией
7. [x] Сохранение конфигурации и данных в копию базы
8. [~] Панель сообщений, проверка синтаксиса, отладка (проверка синтаксиса есть; панели и отладчика нет)
9. [ ] Создание всех физических таблиц новых объектов автоматически + полная правка `CONFIG`

## Общий бэклог

Полный список «сделано / не сделано» по слоям: [`CHECKLIST.md`](CHECKLIST.md).
