# HANDOFF — как продолжить работу над remove-1c

Файл для человека или агента, который продолжает разработку с текущего состояния.
Коротко: что уже работает, где лежит, как проверить, какие задачи свободны и каких
файлов лучше не касаться одновременно.

## 1. Цель и текущая ветка

- Проект: независимый Rust-клон 1С:Предприятие 8.3 (`remove-1c`), рабочая
  директория `C:\Users\victor\Desktop\Projects\1с\1c-clone`.
- Приоритет: **выполнение прикладной логики типовых конфигураций в режиме
  предприятия** (загрузка `.cf`/`.dt`/1CD, запросы, BSL, формы, отчёты/СКД,
  учётные регистры, права). Конфигуратор — вторичный.
- **Ветка политики**:
  - `main` — стабильная ветка (`origin/main` на `bbead86`, W28); новые версии
    туда **не коммитим** — только в отдельную ветку (`victor-*`, `agent-*`,
    `wNN-*`).
  - Текущая рабочая ветка: `victor-w29` (от `main` `bbead86`); в ней W29
    (W28-11 forms-контекст, W28-12 CompiledVm, W28-13 query `ССЫЛКА`/lang).
  - В репозитории уже есть старая удалённая ветка `victor` (`07f05d4`, 19.12.2026)
    с **разошедшейся историей** (до переписывания `main`). Не делайте force-push
    в неё; для новых работ создавайте ветку от актуального `main` (например
    `victor-w25`/`victor-w26`).
  - Субагенты/помощники не коммитят и не пушут; интегратор (основной агент)
    проверяет, обновляет документацию и коммитит в рабочую ветку.
  - В `main` изменения вливает только координатор после зелёных тестов.
- Не коммитить: реальные базы/конфигурации (`.cf`, `.dt`, `1Cv8.1CD`), шрифты,
  проприетарные бинарники/ресурсы, секреты, временные `examples/tmp_*.rs` и
  `target/`.

## 2. Быстрый старт и проверки

Windows, PowerShell 5.1/7, Rust stable. Из корня `1c-clone`:

```powershell
cargo test --lib            # сейчас ~1037+ lib-тестов (9 ignored — тяжёлые/реальные)
cargo test --bin gui        # ~109 GUI-тестов
cargo check --bins
cargo build --release
```

Тяжёлые загрузки реальных конфигураций (УАТ/ЗУП/УПП) требуют 30–170 с и памяти
(на машине 6 ГБ RAM): запускайте **по одной**, при необходимости
`$env:DT_WORKERS='2'`. Не запускайте две тяжёлые загрузки параллельно с
компиляцией.

## 3. Эталонная проверка через реальную 1С (COM)

- На машине установлена 32-битная платформа 1С 8.3.27.1936 и активная лицензия.
- `V83.COMConnector` виден только 32-битному процессу (в 64-битном PowerShell
  ошибка `Class not registered`). Скрипт сам перезапускается в SysWOW64:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File tools\com_oracle.ps1 `
  -Base "C:\Users\victor\Desktop\Projects\1с\configs\1C-tur" `
  -Query 'ВЫБРАТЬ ПЕРВЫЕ 3 Код, Наименование ИЗ Справочник.Туры УПОРЯДОЧИТЬ ПО Код' `
  -MaxRows 3
```

- Реальные тестовые данные **не входят в репозиторий**; локально лежат в
  `..\configs\` (рядом с `1c-clone`): `1C-tur\1Cv8.1CD`,
  `1C-configuration-for-educational-center\1Cv8.1CD`, `УАТ ...\UATProf_2.2.31.1.cf`,
  `ЗУП ...\HRM_3_1_40_24_cf.cf`, `УПП ...\Enterprise_1_3_290_1_cf.cf`,
  `1C-Gitter` (маленькая `.cf` для быстрых проверок форм/отчётов).
- Для сравнения поведения клона с COM пишите временный `examples/tmp_*.rs`
  (через `remove_1c::api::Session::open_base(Path)` или
  `meta::loader::load_configuration_from_cf`), затем **удаляйте** его.
- Внимание: COM-выборка иногда падает с `NullReference` на отдельных сочетаниях
  полей виртуальных таблиц — подбирайте эквивалентный запрос/алиасы.

## 4. Карта кода

| Слой | Файлы | Ответственность |
|---|---|---|
| storage | `src/storage/{cd1,cf,dt,deflate}.rs` | 1CD, `.cf`/`.dt` контейнеры, raw DEFLATE |
| meta | `src/meta/{loader,forms,form_layout,mxl,rights,config_headers,mod}.rs` | CONFIG/метаданные, формы и layout, MXL, роли/RLS, шаблоны (MXL/СКД) |
| core | `src/core/{db,persist,dt_load,raw_store,snapshot,value,...}.rs` | модель данных, загрузка/запись 1CD/`.dt`, снапшоты, права/сессии |
| lang | `src/lang/{lexer,parser,ast,interp}.rs` | BSL: парсер, интерпретатор, платформенные объекты, тесты `tests_*.rs` |
| query | `src/query/{exec,parser,dcs,...}.rs` | язык запросов, виртуальные таблицы, СКД-компоновка |
| forms | `src/forms/{runtime,object_form,managed,default_forms,mod}.rs` | runtime форм списков/элементов/отчётов/обработок, условное оформление |
| GUI | `src/bin/gui.rs`, `src/bin/gui/*.rs` | предприятие/конфигуратор, окна форм, печать |
| tools | `tools/com_oracle.ps1`, `scripts/`, `src/bin/forms_probe.rs` | эталон COM, проверка веток, heavy-lock, merge агентов, канонический пробник форм |

## 5. Что уже проверено и известно (кратко)

- Загрузка: 1CD (`1C-tur`, учебная), `.cf` УАТ 2.2.31.1, ЗУП 3.1.40.24,
  УПП 1.3.290.1, БП 3.0.111 `.dt`; **100% модулей** ЗУП/УПП декодируются и
  парсятся после W21-B (логический размер контейнера модуля, `CfReader`).
- Формы: привязаны формы Report/DataProcessor (УАТ 2656 форм / ЗУП 3338 /
  Gitter 165); условное оформление managed-форм (161 форма/566 правил УАТ);
  runtime `ObjectForm` и GUI-окно форм отчётов/обработок.
- Запросы: сверка с COM (1C-tur/учебная), точечные ссылки, mapped-регистры,
  виртуальные таблицы накопления/бухгалтерии/сведений, 3VL `NULL`,
  `RecordKind` (0 приход/1 расход), субконто/вид баланса счетов, `ИТОГИ`.
- BSL: 169+ тестов `lang::`; JSON/XML, потоки/буферы/DOM/HTML/XPath,
  `ТаблицаЗначений`/`СписокЗначений`/`ДеревоЗначений`, `МенеджерВременныхТаблиц`,
  `БлокировкаДанных`, `ПотокВПамяти`, `БуферДвоичныхДанных`, кодировки и др.
- 1CD запись: справочники/документы/ТЧ/регистры, числовые `_NUMBER`/`_CODE`,
  перечисления и composite `_FldN_RRREF`, `RecordKind`; round-trip на учебной
  базе и `1C-tur`.
- RLS: декодирование ролей/выражений/шаблонов из CONFIG (УАТ: 160 ролей с RLS,
  1722 ограничения после дедупликации); большинство — шаблоны БСП, требуют
  регистров доступа/сеансовых параметров → пока fail-closed.
- **W25 завершена** (ветка `victor-w25`, тесты 1056 lib / 110 GUI):
  - СКД: `DcsTemplateDef` из `[2,6,desc]` (24-байтный префикс + BOM-XML),
    `DcsSchema`/`DcsReport`, `execute_data_composition`, `ObjectForm` и
    GUI-кнопка «Сформировать»; УАТ 264 схемы/209 собрано, ЗУП 243/117,
    `1C-tur` 3/3 отчёта исполнены (10/17/6 строк). См. ограничения в
    `CHECKLIST.md` (один query-набор, `{ГДЕ}`-расширения, сложные итоги).
  - BSL managed-форм: контекст `ИмяФормы`/`ЭтаФорма`/`Элементы`/`Команды`/
    `Реквизиты`/`Параметры`, UI-функции, объединение `#Если` общих модулей;
    Gitter 40 Report/DP-форм: open_failed 0, clean 10→12/40; осталось передать
    контекст/реквизиты из `ObjectForm` и связать объектные модули обработок.
  - 1CD запись: `RefIds` для enum/mapped-объектов, `TypeDef::Any` с ссылками,
    `_FldN_RRREF` + `TYPE`/`RTREF`; round-trip учебной базы и `1C-tur`.

- **W29 завершена** (ветка `victor-w29`, тесты 1363 lib / 143 GUI / 10 server):
  - forms-контекст: резолв объекта по владельцу формы, стандартные параметры/свойства;
    400 форм УАТ opened 384→400, failed 16→0, clean 177→180, команды 66/34→70/30.
  - CompiledVm: host-интерфейс, новые опкоды и builtins; УАТ 491/541 процедур (90.8%)
    на поддержанных опкодах (было 23), УПП 11/13 (84.6%).
  - query/lang: оператор `ССЫЛКА`/`REF`, `ИсточникиДанных` СКД, диалог периода,
    `МенеджерЗаписи.Выбран()`, `Константы.Получить()` по типу.

## 6. Ускорение цикла разработки (W28-9)

Канонический пробник managed-форм — `src/bin/forms_probe.rs` (read-only, без
временных `examples/tmp_*.rs`): грузит конфигурацию через `Session`/loader с
тёплым кэшем layout форм, перечисляет формы детерминированно
`(kind, object, form)`, открывает каждую через `ObjectForm::open` и выполняет
первую executable-команду (общий бюджет `--cmd-max`). Ошибки группируются в
категории: числа → `N`, аргументы в кавычках `"..."`/`«...»` → заглушки,
первая строка, обрезка до 160 символов; к категориям добавляются префиксы
`open_failed:`, `module_error:`, `cmd:`.

Алиасы `--config`: `UAT`, `ZUP`, `UPP` — поиск реальных `.cf`
(`UATProf_2.2.31.1.cf`, `HRM_3_1_40_24_cf.cf`, `Enterprise_1_3_290_1_cf.cf`)
в `C:\Users\victor\Desktop\Projects\1c\configs` (override `REMOVE1C_REAL_CONFIG_DIR`);
`InfoBaseClone` — `C:\Users\victor\Documents\InfoBaseClone` (каталог с `1Cv8.1CD`).
Также принимается любой путь к `.cf`/`.dt`/`1CD` или каталогу базы; `.dt`
грузится в config-only режиме (`Session::open_dt_config`), 1CD — `Session::open_base`.

```powershell
# быстрая проверка на демо-базе
cargo run --bin forms_probe -- --config InfoBaseClone --cmd-max 5

# canary-набор (~30-50 курируемых форм по топ-категориям; отсутствующие пропускаются с пометкой)
cargo run --release --bin forms_probe -- --config UAT --canary

# выборка 400 форм, 100 команд, топ-15 категорий, JSON в stdout и полный JSON в файл
cargo run --release --bin forms_probe -- --config UAT --offset 0 --limit 400 --cmd-max 100 --top 15 --json --out target\uat_probe_400.json

# одна форма + подробный след (точное kind.object.form / object.form / form, иначе первое вхождение подстроки)
cargo run --release --bin forms_probe -- --config UAT --only-name "Catalog.уатТС.ФормаЗаполнения" --trace

# фильтры по виду объекта и имени
cargo run --release --bin forms_probe -- --config UAT --kind Report --kind DataProcessor --filter Обмен --limit 50
```

Замеры W28-9 (release, УАТ 2.2.31.1, один тяжёлый прогон за раз, кэш layout тёплый):

| Режим | Форм | load | probe | total | open clean/with_error/failed | cmd ok/err |
|---|---|---|---|---|---|---|
| `--canary` | 47 (0 missing) | 4.7 с | 6.1 с | **10.7 с** | 17 / 29 / 1 | 16 / 16 (32) |
| `--offset 0 --limit 400 --cmd-max 100` | 400 | 5.1 с | 44.3 с | **49.4 с** | 171 / 213 / 16 | 64 / 36 (100) |
| без ограничений (все виды, 1 команда на форму) | 2656 | 4.4 с | 395.9 с | **400.2 с** | 790 / 1805 / 61 | 1012 / 552 (1564) |

По умолчанию перечисляются формы **всех** видов объектов (УАТ: 2656 форм);
для среза, сравнимого с W26-17/W28-7 (Report/DataProcessor/Catalog/Document,
УАТ: 2066 форм), добавьте `--kind Report,DataProcessor,Catalog,Document`.
Canary-набор (47 форм: Catalog/Document/Report/DataProcessor/регистры/
бизнес-процессы) покрывает топ-категории полного прогона: пустые
compiled-модули (`уат*ФормаСписка/Элемента`), `поле не найдено:
ОписаниеДопРеквизитов`, `empty query text`, `Для Каждого`, `индексация
Соответствие`, `метод Свойство/Пустая/Добавить/Получить/Количество`,
`КомпоновщикНастроекКомпоновкиДанных`, `ОжидаемыеТипы`, отмену открытия и
чистые формы с командами/результатами. Canary удобен для итераций (~11 с всю
загрузку), 400/100 — для выборки по топ-категориям, полный прогон — перед
коммитом/для отчёта.

Вывод: `tested/opened/open_clean/open_with_error/open_failed/cmd_tried/cmd_ok/cmd_err`,
`top categories`, время `load`/`probe`/`total`; `--out` пишет полный JSON со
всеми формами (статус `clean|with_error|failed`, ошибки, команда, сообщения,
`elapsed_ms`, категории). Коды выхода: 0 — прогон выполнен (даже если формы
падают), 2 — ошибка аргументов/пути конфигурации, 1 — ошибка загрузки/записи.
`--cmd-max` по умолчанию не ограничен (одна первая команда на каждую открытую
форму). `--offset/--limit` применяются после canary/фильтров.

### Один тяжёлый прогон за раз: `scripts/heavy_lock.ps1`

Тяжёлые загрузки/пробы/полные тесты запускайте через межпроцессный lock-файл
(по умолчанию `C:\tmp\rea-tools\heavy.lock`, override `-LockPath` или
`REMOVE1C_HEAVY_LOCK`): эксклюзивный `FileShare.None`-хэндл, ожидание до
`-TimeoutSec` (exit 3 по таймауту), блокировка снимается ОС при падении
процесса и файл удаляется в `finally`; печатает время ожидания/владения.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\heavy_lock.ps1 -TimeoutSec 1800 `
  -Command "target\release\forms_probe.exe --config UAT --canary"
# из PowerShell-сессии (ExecutionPolicy ByPass) также работает -ScriptBlock:
.\scripts\heavy_lock.ps1 -TimeoutSec 1800 -ScriptBlock { cargo test --lib }
```

### Итерации и тесты

- Во время правок гоняйте нужный срез: `cargo test --lib lang::`,
  `cargo test --lib forms::object_form`, `cargo test --lib query::`,
  `cargo test --bin forms_probe`, `cargo check --bins`.
- Перед коммитом — полный набор: `cargo test --lib` (baseline 1338 passed,
  0 failed, 9 ignored), `cargo test --bin gui` (143), `cargo test --bin remove1c-server` (10).
- Тяжёлые guarded-тесты (`REMOVE1C_REAL_BASE_TEST=1 cargo test --lib ... -- --ignored`)
  не запускайте параллельно с компиляцией/другими пробами; для замеров берите
  release-сборку `forms_probe` и сравнивайте одинаковые `offset/limit/cmd-max`.
- Кэш layout форм и `target/` переиспользуются между запусками: повторный
  прогон на той же базе быстрее (тёплый кэш). Не удаляйте общий кэш/`target`
  во время чужого прогона.

### Merge ветки агента: `scripts/merge_agent.ps1`

Координатор запускает из main-репозитория (`C:\Users\victor\Desktop\Projects\1c\1c-rust`):
проверка чистоты `main`, `git fetch`, `git merge --no-edit <branch>`, при
конфликте — список файлов и `git merge --abort` (main не меняется); затем
`cargo test --lib`, `--bin gui`, `--bin remove1c-server` (при падении — стоп без
push, печатается исходный HEAD для явного локального `git reset --hard`),
`git push origin main`, сброс worktree агента на `main` (`reset --hard main`,
только если worktree чист и на ветке агента). Без force.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\merge_agent.ps1 -Branch agent-a -DryRun   # показать план
powershell -ExecutionPolicy Bypass -File scripts\merge_agent.ps1 -Branch agent-a            # merge + тесты + push + reset
powershell -ExecutionPolicy Bypass -File scripts\merge_agent.ps1 -Branch agent-b -NoPush    # локальный merge без push
```

## 7. Свободные задачи (берите и помечайте в `TASKS.md`)

Подробности и актуальные пометки — в `TASKS.md` (раздел «Свободные задачи»).
Ниже безопасные для параллельной работы направления; перед стартом проверьте,
что файлы не заняты другим исполнителем.

- **W26-1 (СКД, продолжение W25-A)**: довести парсер/исполнение реальных схем
  СКД (несколько query-наборов и связи, `DataSetObject`/`DataSetUnion`,
  `{ГДЕ}`/`{ВЫБОР}`-расширения, сложные `totalField`, OR-фильтры,
  оформление/диаграммы) — `src/query/dcs.rs`, `src/meta/loader.rs`,
  `src/forms/object_form.rs`, `src/bin/gui/enterprise_shell.rs`.
- **W26-2 (реальные managed-формы)**: передать контекст формы из `ObjectForm`
  в `Interp` (`run_module_with_db_mut_with_form`), инжектить реквизиты/параметры
  формы (`ВладелецФормы`, `Отбор`, `КлючУникальности`, ...), связать объектные
  модули обработок (`ЭтотОбъект`/`ОбработкаОбъект`), декодировать макеты —
  `src/forms/object_form.rs`, `src/lang/interp.rs`, `src/lang/mod.rs`,
  `src/meta/form_layout.rs`, `src/meta/forms.rs`, `src/bin/gui/enterprise_shell.rs`.
- **W26-3 (СКД/отчётные объекты BSL)**: `СхемаКомпоновкиДанных`,
  `ПроцессорКомпоновкиДанных`, `ПостроительОтчета`, `ПолеКомпоновкиДанных`,
  `ПараметрВыбора` — `src/lang/interp.rs`, `src/query/dcs.rs`.
- **W26-4 (RLS выполнение)**: разворачивание шаблонов БСП/сеансовые параметры/
  регистры доступа (`КлючиДоступа*`, `СоставыГруппПользователей`) и
  автоподключение шаблонов из загрузчика — `src/meta/rights.rs`,
  `src/meta/config_headers.rs`, `src/meta/loader.rs`, `src/query/exec.rs`.
- **W26-5 (1CD/данные)**: полный round-trip оставшихся видов (планы счетов/
  видов характеристик/расчёта, регистры расчёта, `.dt` запись/снапшоты),
  сверка с COM — `src/core/persist.rs`, `src/core/dt_load.rs`,
  `src/core/snapshot.rs`.
- **W26-6 (COM-эталон и запросы)**: расширять дифференциальные проверки
  (виртуальные таблицы, JOIN/ИТОГИ/функции, форматирование), чинить
  расхождения — `src/query/*`, `tools/com_oracle.ps1`.
- **W26-7 (BSL-платформа)**: следующие по частоте объекты/методы из реальных
  модулей (например `Картинка`, `СжатиеДанных`, оставшиеся методы
  потоков/таблиц/форм, `МенеджерВременныхТаблиц` с материализацией) —
  `src/lang/interp.rs`.
- **W26-8 (GUI/предприятие)**: условное оформление/настройки динамических
  списков, формы выбора, печать/предпросмотр, сценарии рабочих мест —
  `src/forms/*`, `src/bin/gui/*`.
- **Старые свободные заявки** (в `TASKS.md`): preview применения конфигурации
  (`api.rs/main.rs`), создание/удаление объектов в конфигураторе
  (`gui.rs`), создание недостающих таблиц регистров при сохранении
  (`storage/cd1.rs`/`core/persist.rs`).

## 8. Правила безопасной параллельной работы

1. Задача = один исполнитель; перед работой пометьте `[claimed by <ветка/агент>]`
   в `TASKS.md`.
2. Не редактируйте одновременно одни и те же файлы разными исполнителями.
   Разделяйте по слоям (см. карту кода).
3. Субагенты не коммитят/не пушут; отчёт + тесты → интегратор.
4. Тесты только на синтетических фикстурах; реальные конфигурации/базы
   используются локально для замеров и не попадают в git.
5. Не оставляйте неработающих кнопок-заглушек; неизвестное поведение помечайте
   `modeled`/`fail-closed` и фиксируйте в отчёте/CHECKLIST.
6. Перед коммитом: `cargo test --lib`, `cargo test --bin gui`,
   `cargo check --bins`; обновить `ROADMAP.md`, `TASKS.md`, `CHECKLIST.md`,
   `docs/UATPRO_2.2_AUDIT.md`; удалить временные `examples/tmp_*.rs`.
