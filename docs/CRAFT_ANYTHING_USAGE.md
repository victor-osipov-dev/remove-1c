# Craft Anything: разбор и практическое руководство для remove-1c

> **Дисклеймер.** Документ — результат read-only исследования (19.12.2026) внешнего open-source проекта [storytold/craft-anything](https://github.com/storytold/craft-anything). Craft Anything используется **только как внешний измерительный инструмент** на нашей машине и не входит в remove-1c. remove-1c остаётся независимым проектом и не аффилирован с «1С»; условия личного использования — в [`DISCLAIMER.md`](../DISCLAIMER.md). **В репозиторий не копируются проприетарные ассеты, бренд, шрифты, иконки и ресурсы 1С, а также бренд, логотипы, шрифты и ассеты Craft Anything (ArtCraft).** Замеры (координаты, размеры, цвета, поведение) используются только как факты для совместимой реализации.

## 1. Вердикт коротко

| Вопрос | Ответ |
|---|---|
| Что это | Open-source (MIT OR Apache-2.0) настольное приложение + CLI + MCP-сервер на чистом Rust (ArtCraft Team / storytold). Слоган: «изучает любой софт реальными инструментами инспекции, затем агент строит свою версию, затем сверка». 315 инструментов движка в 17 наборах; каждый — MCP-тул и CLI-команда. Статус: **early alpha**. |
| Есть ли что-то про 1С | **Нет.** Поиск по `1cv8`, `1C:Enterprise`, `BSL`, `EPF`/`ERF`, `.cf`, `COMConnector`, `V8Unpack`, `Configurator` — 0 совпадений (`BSL-1.0` в `deny.toml` — это лицензия Boost Software License, а не язык 1С). |
| COM / type library | Нет: `ITypeLib`, `IDispatch`, `CLSID`, `ProgID`, `oleaut32` в коде не встречаются. |
| OCR | Нет: `ocr`, `tesseract`, `Windows.Media.Ocr` не встречаются. |
| Форматы 1С | Нет: ни `1Cv8.1CD`, ни `CONFIG`/`DBNames`/`DBSCHEMA`, ни `.dt`, ни `.epf`/`.erf`. Из БД — только SQLite (`db_sqlite_show`). |
| Что реально полезно | 1) снимок окна нативного приложения (`native_window_capture`); 2) чтение и обход UI по Windows UI Automation (`runtime_ui_read`, `runtime_ui_walkthrough_record`); 3) сверка двух PNG (`web_pixels_compare`: tolerance, bbox, `layout_similarity`, SSIM); 4) PE-инвентаризация бинарников 1С в Deep-режиме (`core_target_triage`, `native_layout_show`, `native_pe_resources_list`, `native_library_calls_list`, `native_offered_symbols_list`, `native_publisher_show`, `app_folder_explain`); 5) методология evidence-записей (confidence / coverage / limitations). |
| Что НЕ применимо | 1С-специфика (её нет), COM-автоматизация, OCR, измерение палитры/шрифтов/отступов нативных окон, «rebuild»-воркфлоу Study → Build → Check → Ready, веб-инструменты CDP (только для сайтов), Android/iOS/игры. |
| Prebuilt Windows | Да. Стабильный **v0.7.0** (08.12.2026): `craft-anything-0.7.0-windows-x64-portable.zip` (~70,3 МБ; внутри `craft-anything.exe` + `craft-anything-cli.exe` + `portable.txt` + лицензии — по `packaging/windows/package.ps1`), `craft-anything-0.7.0-windows-x64.msi` (58,3 МБ), а также arm64-варианты. Ночные `...-windows-x86_64-nightly.zip` (~54,7 МБ) CLI **не содержат** — только GUI. |
| Rust | Требуется **1.97+** (`rust-version = "1.97"`, edition 2024). Локально: `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `cargo 1.99.1`, toolchain `stable-x86_64-pc-windows-msvc` — подходит. |

## 2. Локальное окружение (проверено 19.12.2026)

### 2.1. 1С:Предприятие установлена

| Что | Где | Детали |
|---|---|---|
| 8.3.27.1936 (основная) | `C:\Program Files (x86)\1cv8\8.3.27.1936\` | В `bin\` 578 файлов, 12 `.exe`: `1cv8.exe` (1 477 432 Б — толстый клиент, он же исполняемый файл конфигуратора), `1cv8c.exe` (1 300 280 Б — тонкий клиент), `1cv8s.exe` (1 275 704 Б — ещё один exe того же билда; его роль в этом обзоре не проверялась), `addnhost64.exe`, `addnhost32.exe`, `clsvm64.exe` (~17,5 МБ), `clsvm32.exe` (~15,1 МБ), `chdbfl.exe`, `cnvdbfl.exe`, `dbgs.exe`, `dumper.exe`, `instmng.exe`. Крупные модули: `backend.dll` (~23,4 МБ), `frntend.dll` (~16,6 МБ), `mngbase.dll` (~9,0 МБ), `mngcln.dll`, `mngcore.dll`, `mngdsgn.dll`, `mngsrv.dll`, `mngui.dll`, `config.dll`, `configshell.dll`, `ext.dll`, `basic.dll`, `bsl.dll`, `core83.dll`, `WebKit.dll`, `JavaScriptCore.dll` и др. Каталоги: `docs`, `ExtDst` (агенты клиент-серверного взаимодействия), `licenses`, `readme`; `conf` пуст. |
| 8.3.18.1741 (`1cv8t`, учебная) | `C:\Program Files (x86)\1cv8t\8.3.18.1741\bin\` | `1cv8t.exe`, `1cv8ct.exe`, `1cv8st.exe`, `chdbflt.exe`, `dbgst.exe`, `dumpert.exe`. |
| Общие файлы | `C:\Program Files (x86)\1cv8\common\` | `1cestart.exe`, `1ceunt.dll`, `haspdinst.exe`. |
| Записи об установке | Uninstall (HKLM/WOW6432Node) | «1C:Предприятие 8 (8.3.27.1936)» → `C:\Program Files (x86)\1cv8\8.3.27.1936\`; «1C:Предприятие 8 (8.3.18.1741)» → `C:\Program Files (x86)\1cv8t\8.3.18.1741\`. |
| Реестр | `HKLM\SOFTWARE\1C`, `HKLM\SOFTWARE\WOW6432Node\1C`, `HKCU\SOFTWARE\1C` | Отсутствуют. В `HKCR` зарегистрировано 22 класса `V83.*`: `V83.COMConnector` (+`.1`), `V83.Configuration`, `V83.ConfigurationExtension`, `V83.ConfigurationInstallScript`, `V83.ConfigurationManifest`, `V83.ConfigurationUpdate`, `V83.ExternalProcessing`, `V83.ExternalReport`, `V83.InfoBase`, `V83.InfoBaseList`, `V83.InfoBaseListLink`, `V83.InfoBaseLocks`, `V83.InfoBaseLog`, `V83.Profile`, `V83.DataTransfer`, `V83.GraphScheme`, `V83.TableDocument`, `V83.CodeSnippets`, `V83.GeoMap`, `V83.HelpInfo`, `V83.PerformanceTest`. Это точки COM-автоматизации (для собственных скриптов-эталонов; Craft Anything их не использует). |
| Процессы | — | На момент проверки запущен `1cv8t` (PID 18760). |

Замечание: в `README.md` проекта эталон описан как «учебная 8.3.27.1508 в Windows-VM», а на этой машине стоят 8.3.27.1936 и 8.3.18.1741 (`1cv8t`). Версии различаются — в каждом замере фиксируйте, с каким билдом снят эталон.

### 2.2. Rust

- `rust-version = "1.97"` (workspace `Cargo.toml`, edition 2024); в README — «Requires Rust 1.97 or newer».
- Локально: `rustc 1.99.1 (58cf8f9c3 2026-10-13)`, `cargo 1.99.1`, `stable-x86_64-pc-windows-msvc (default)`, `git 2.51.0.windows.2` — сборка возможна без обновления toolchain.

## 3. Что внутри Craft Anything

Локальная копия для изучения (вне нашего репозитория): `C:\Users\victor\AppData\Local\Temp\opencode\craft-anything` — shallow `git clone --depth 1`, 38,9 МБ, 1354 файла (репозиторий на GitHub — ~33 МБ).

- `apps/craft-anything` — GUI (egui); `apps/craft-anything-cli` — CLI и MCP-сервер; `apps/craft-anything-web` — WASM-вьюер.
- `crates/engine` — реестр инструментов и `src/tools/*` (session, artifact, window, apple_runtime, program_facts, native_formats, browser, website, process, database, managed, java и т.д.); `src/clean_room.rs` — белый список Clean room.
- `crates/platform` — окна (`xcap`, захват окна), процессы, UIA-скрипты; `crates/formats` — PE/ELF/Mach-O, .NET (ECMA-335), Authenticode, SQLite, PE-ресурсы, game/audio-форматы; `crates/disasm` — свой декодер x86-64/ARM и pseudo-C; `crates/analysis`, `crates/ai` (адаптеры Claude Code, Codex, Copilot, Grok, Kimi, ACP), `crates/mcp`, `crates/ui-egui`, `crates/setup`, `xtask`.
- Документация: `docs/tools.md` (полный каталог 315 инструментов), `docs/tool-status.md` (что проверено на реальных входах), `docs/cli.md`, `docs/pitfalls.md`, `docs/STATUS.md`, `docs/ROADMAP.md`.

### 3.1. CLI

`craft-anything-cli` — подкоманды: `commands` (список всех тулов), `capabilities` (что доступно на этой машине), `mcp`, `doctor`, `setup`, `uninstall`, `triage <файл>`, `report`, `chat`, `rebuild`, `ai`, а также **каждый тул как подкоманда**: `craft-anything-cli <tool-id-через-дефисы> [--параметр значение | --json '{...}']`. Глобальные флаги: `--deep` / `--clean-room` (режим на запуск), `--project <папка>`, `--allow-run` (разрешить тулы, запускающие код/меняющие устройство, без спроса), `--format json|…`, `--compact`, `--output-format`. Имена опций — из JSON-схемы тула, `_` → `-`; надёжный универсальный способ — `--json '{...}'`; справка: `craft-anything-cli <tool> --help`.

Каждый вызов CLI — отдельная сессия (активный таргет/сессия между вызовами не сохраняются), поэтому тулы, работающие по `pid` или по путям к PNG, вызывать можно поодиночке; для серий замеров удобнее MCP.

### 3.2. MCP

`craft-anything-cli mcp` — MCP-сервер на stdin/stdout (`--all-tools`, `--restricted`, `--allow-web`, `--allow-capture`, `--inbox <папка>`, `--targets <json>`). Имена MCP-тулов = id с подчёркиваниями (`runtime_ui_read`, `native_window_capture`, …). Ответы — evidence-записи; у больших результатов есть `detail: "summary"` и постраничный `core_evidence_browse`. MCP удобен, когда наш агент хочет вызвать несколько тулов подряд в одной сессии (например, `native_window_capture` + `core_evidence_show`).

### 3.3. Clean room и Deep

- **Clean room** (по умолчанию): работают только тулы из белого списка `crates/engine/src/clean_room.rs` — «смотреть снаружи, как пользователь»: `native_window_capture`, `runtime_ui_read`, `runtime_ui_walkthrough_record`, `runtime_walkthrough_record`, `runtime_captures_compare`, `web_pixels_compare`, `web_page_screenshot_take`, `web_site_capture`, `adb_screenshot_take` и др. Плюс сессия/evidence/отчёты/настройки.
- **Deep** (`--deep` на запуск, `settings_set deep_mode true` или переключатель в приложении): разрешено всё, что читает код и файлы цели, — PE-тулы, `core_target_triage`, `app_folder_explain`, строки, дизассемблер, Ghidra (если установлена). Отказ в Clean room: `details.reason = "clean_room"`.
- Clean room — это правило продукта, а не изоляция ОС: скрипты и запускаемые программы выполняются с правами пользователя.

### 3.4. AI не обязателен

Инспекция (все тулы, `triage`, `report`) работает без AI и без агентов. AI нужен только для `chat` и `rebuild` (нужен установленный Claude Code или иной адаптер/API-ключ) — для наших задач это не требуется и в этом обзоре не проверялось.

## 4. Что из Craft Anything реально применимо к remove-1c

| Тул | Что делает | Как помогает нам | Оговорки |
|---|---|---|---|
| `native_window_capture` | Запускает программу (абсолютный путь к `.exe`, `args`, `working_directory`), ждёт окно (`wait_secs`, по умолчанию 8, максимум 120), снимает PNG самого большого видимого окна процесса (через `xcap`), по желанию сохраняет UI-дерево в JSON, затем закрывает процесс (3 с на выход, потом kill). | Быстрый способ получить эталонный скриншот окна 1С вместе с UIA-деревом, не писать свой захват. | Запускает и затем закрывает процесс — только на копии базы/стенде. Требует согласия (Launch process). Пути `output`/`ui_tree` абсолютные, папка должна существовать. |
| `runtime_ui_read` | Читает дерево UI Automation запущенного процесса по `pid` (или `window_id` = HWND): узлы с `depth`, `role` (ControlType), `title` (Name), `identifier` (AutomationId), `class`, `frame {x,y,w,h}`, `enabled=false`, `value` (ValuePattern, ≤ 500 символов). Парольные поля не читаются. `max_nodes` по умолчанию 5000. | Даёт **измеренные** координаты/размеры/заголовки контролов 1С для UI_COMPATIBILITY_AUDIT/UI_COMPATIBILITY_RESEARCH — если UIA их видит. | На Windows реализовано встроенным PowerShell-скриптом на `UIAutomationClient`. Авторы проверяли на WinForms-окне, **не на 1С**. Интерфейс 1cv8.exe/конфигуратора — собственный рендер, не стандартные Win32-контролы, поэтому дерево может быть бедным (только окно/панель) — это гипотеза, её надо проверить замером. Скриншот в `runtime_ui_read` документирован для macOS 14+; на Windows PNG берите через `native_window_capture` или своими средствами. |
| `runtime_ui_walkthrough_record` | Выполняет шаги над запущенным процессом: `press` (invoke → toggle → select → expand), `expand`, `collapse`, `toggle`, `select`, `focus`; элемент ищется по **точному** `title` (Name) или `identifier` (AutomationId); после шага пауза 400 мс; возвращает `nodes_before`, `nodes_after`, `steps` (dispatched / element_not_found / not_supported / unknown_action / failed). | Автоматическое открытие меню/диалогов 1С для снятия состояний, если UIA их различает. | Меняет состояние UI; только стенд/копия. Для 1С применимость целиком зависит от глубины UIA-дерева (см. выше). |
| `web_pixels_compare` | Чистое сравнение двух PNG: `before`/`after` как `{path}` или `{base64}`; `tolerance` 0..255 (порог по каналу); результат: `comparable`, `identical`, `width`/`height`, `total_pixels`, `differing_pixels`, `difference_fraction`, `max_channel_delta`, `changed_bounding_box`; без возврата пикселей. При `common_area: true` сравнивает общую область (левый верхний угол) и добавляет `layout_similarity` (доля 16-px тайлов с совпадающим средним цветом) и `perceptual_similarity` (средний SSIM яркости: края, текст, текстура). `ignore` — маска шумящих областей. | Сверка нашего GUI (`gui.exe`) с эталонным скриншотом 1С: одна цифра «насколько похоже» + bbox самых больших расхождений. Работает в Clean room, браузер не нужен, несмотря на префикс `web_`. | Только одинаковые (или приведённые к одному размеру) окна, одинаковые DPI/тема/шрифтовой рендеринг. Разные размеры — используйте `common_area`. Цвета/палитру/отступы не измеряет — только сравнивает. |
| `runtime_captures_compare` | Сравнение двух записей `runtime_walkthrough_record` (терминал, exit, ФС, события). | Для GUI 1С бесполезно (это для консольных программ). | Не про GUI. |
| `core_target_triage` | «Что это за файл»: PE/ELF/Mach-O/.NET/…, архитектура, секции, первые выводы, следующие шаги. | Инвентаризация `bin\1cv8.exe` и DLL: формат, разрядность, секции. | Deep. Читает файл цели. |
| `native_layout_show` | Секции/сегменты, символы, релокации, импорты/экспорты, mitigations, info. | Карта модулей 1С: какие библиотеки, какие импорты, защиты. | Deep. |
| `native_pe_resources_list` | Ресурсы PE: тип, имя, язык, RVA, размер, смещение, codepage, sha256; группы иконок; version info (`ProductName` и т.п.); manifest. | Посмотреть версию/манифест/состав ресурсов бинарника 1С. | Deep. Содержимое ресурсов — проприетарно: **не копировать** иконки/строки/картинки в наш репозиторий. |
| `native_library_calls_list` | Импорты по библиотекам (по имени/hint или ordinal; обычные, delay-load, bound). | Понять, какие системные/DLL-зависимости у модулей 1С. | Deep. |
| `native_offered_symbols_list` | Экспорты: ординалы, имена, forwarders. | Кто что экспортирует (например, `core83.dll`, `backend.dll`). | Deep. |
| `native_publisher_show` | Authenticode-блок: цепочка сертификатов, подписант, алгоритм, сверка хэша файла с подписанным. | Проверить подпись эталонных exe/msi (не подменён ли файл). | Deep. Не проверяет доверие/revocation/метки времени. |
| `app_folder_explain` | Эвристики «на чём построено приложение» по папке: движки, бандлы, главный исполняемый файл. | Быстрый обзор каталога установки 1С. | Deep. Только имена и начала файлов; для 1С ценность низкая. |
| `native_functions_list`, `native_strings_find`, `native_function_pseudocode`, `native_call_graph_show` и др. | Свой дизассемблер/декомпилятор x86-64 (плюс Ghidra в Deep, если установлена), строки, перекрёстные ссылки, граф вызовов. | Исследование «как устроен 1cv8.exe» в личных/учебных целях. | Deep. Pseudo-C — эвристика; большие оптимизированные бинарники 1С дают ограниченную отдачу. Коммерческую логику 1С это не «открывает». |
| `managed_*` | .NET-сборки: обзор, типы/методы, ILSpy (если установлен). | Если среди модулей 1С встретится .NET-сборка. | Не проверялось на 1С. |
| `core_text_read`, `core_archive_show`/`extract`, `core_evidence_export`/`import` | Чтение текста, архивы, экспорт/импорт evidence. | Хранение и перенос результатов замеров. | — |

**Чего в Craft Anything нет и что придётся делать самим:**

- **Палитра, цвета, шрифты, отступы, границы панелей** нативных окон. Фраза README «measured layout, colours, fonts and spacing» относится к **веб-страницам** (CDP/DOM), а не к нативным приложениям. Для 1С цвета/координаты снимаем сами (скриншоты + собственные скрипты; в Temp уже есть `ocr_*.json` и скрипты замеров).
- **OCR.** UIA отдаёт только текст контролов; для пиксельного рендера 1С (собственные шрифты/отрисовка) текст с картинки придётся распознавать своим OCR.
- **COM / type library.** `V83.COMConnector`, `V83.ExternalProcessing`, `V83.ExternalReport` и т.п. — только напрямую (например, `New-Object -ComObject V83.COMConnector` в PowerShell) или нашей реализацией.
- **Форматы 1С** (`1Cv8.1CD`, `CONFIG`, `DBNames`, `DBSCHEMA`, `.dt`, `.epf/.erf`) — только наши `cd1info`/`cd1config`/`meta_info` и парсеры в `src/`.

## 5. Что НЕ применимо (явно)

- Специфика 1С (её нет), COM-автоматизация, OCR, разбор форматов 1С и 1CD/DBF (из БД — только SQLite).
- Веб-тулы (`web_page_show`, `web_snapshots_compare`, `web_site_capture`, `web_walkthrough_record`, `js_*`, Electron) — только для сайтов/Chromium; нативная 1С к ним отношения не имеет. (`web_pixels_compare` — исключение: это чистая функция над PNG.)
- «Rebuild»-воркфлоу Study → Build → Check → Ready и `rebuild`/`chat`/`ai` — заточены под сайты/игры/приложения и требуют coding-агента; для 1С не используются.
- Android/adb/Frida/GDB/игровые движки/прошивки/пакеты — мимо.
- `runtime_walkthrough_record` / `runtime_captures_compare` — для консольных программ, не для GUI.
- Автоматическое создание готового решения Craft Anything не делает: он даёт инструменты наблюдения и сверки, а не готовую замену.

## 6. Установка и первый запуск (без сборки)

1. Скачать стабильный portable zip x64 v0.7.0 (~70,3 МБ):
   `https://github.com/storytold/craft-anything/releases/download/v0.7.0/craft-anything-0.7.0-windows-x64-portable.zip`
   (есть также `craft-anything-0.7.0-windows-x64.msi`, `...-windows-arm64-portable.zip`, `...-windows-arm64.msi`; в релизе лежит `SHA256SUMS.txt` — сверить хэш).
   Ночные сборки (`...-windows-x86_64-nightly.zip`) CLI не содержат — не брать, если нужен `craft-anything-cli.exe`.
2. Распаковать в Temp, например `C:\Users\victor\AppData\Local\Temp\opencode\craft-anything-0.7.0-portable\`. Внутри: `craft-anything.exe`, `craft-anything-cli.exe`, `portable.txt` (настройки хранятся рядом), тексты лицензий. **В наш репозиторий ничего из этого не копировать.**
3. Проверить:
   ```powershell
   $cli = "C:\Users\victor\AppData\Local\Temp\opencode\craft-anything-0.7.0-portable\craft-anything-cli.exe"
   & $cli --version
   & $cli commands        # все 315+ тулов по наборам
   & $cli capabilities    # что доступно на этой машине
   ```
   (Эти шаги в рамках обзора не выполнялись — zip не скачивался; проверка запланирована.)
4. При желании — сборка из исходников (Rust 1.99.1 подходит): `cargo install --path apps/craft-anything-cli` в локальной копии или `cargo run --release -p craft-anything`. Не проверялось; тянет git-зависимости `storytold/craft-libs` и долгую сборку.

## 7. Чек-лист измерений 1С (screenshots / layout / сверка)

**A. Подготовка**
- [ ] Работать только с **копией** базы/стендом; оригинальную базу не трогать (правило из `README.md`).
- [ ] Зафиксировать условия эталона: билд 1С (`8.3.27.1936` или `1cv8t 8.3.18.1741`), масштаб DPI и разрешение экрана, тему оформления, версию Windows. Для сравнения скриншотов условия должны совпадать.
- [ ] Распаковать portable zip v0.7.0, выполнить `commands`/`capabilities`.

**B. Снимок окна эталонной 1С**
- Вариант 1 — Craft Anything сам запускает и снимает (процесс будет закрыт через ~3 с после снимка):
  ```powershell
  & $cli native-window-capture --json '{"program":"C:\\Program Files (x86)\\1cv8\\8.3.27.1936\\bin\\1cv8.exe","args":["/Designer"],"working_directory":"C:\\Work\\1c-ref-copy","wait_secs":20,"output":"C:\\Work\\1c-ref-copy\\ref-main.png","ui_tree":"C:\\Work\\1c-ref-copy\\ref-main.ui.json"}'
  ```
  (папки для `output`/`ui_tree` должны существовать; `args` — по необходимости; возможно, потребуется `--allow-run`).
- Вариант 2 — 1С уже запущена вручную (например, `1cv8t`, PID 18760): прочитать UIA-дерево по `pid` и при необходимости сохранить его:
  ```powershell
  & $cli runtime-ui-read --json '{"pid":18760,"accessibility":true,"max_nodes":5000}'
  ```
  Скриншот окна на Windows — через `native_window_capture` или своими средствами.
- [ ] Оценить дерево: число узлов, роли, `frame`. Если узлов 1–5 на окно или только окно/панель — зафиксировать вывод «UIA для 1cv8.exe/конфигуратора неприменима (собственный рендер), UI измеряем только попиксельно» и перейти к п. D.

**C. Обход состояний (только если UIA работает)**
- [ ] `runtime-ui-walkthrough-record --json '{"pid":<PID>,"steps":[{"action":"press","element":"<точный заголовок или AutomationId>"}]}'` — открыть нужные меню/диалоги и сохранить `nodes_before`/`nodes_after` как эталон состояний. Только стенд/копия: тул меняет UI.

**D. Пиксельные измерения (наши, вне Craft Anything)**
- [ ] Границы панелей, цвета, отступы, размеры шрифтов, состояния (обычное/наведение/нажатое/неактивное) — скриншоты + собственные скрипты (PIL/numpy) и OCR для текста. Результаты — в `UI_COMPATIBILITY_AUDIT.md` / `UI_COMPATIBILITY_RESEARCH.md` с пометкой, как измерено.

**E. Сравнительная сверка с эталоном**
- [ ] Привести окна к одинаковому размеру (одинаковое состояние, DPI, тема), затем:
  ```powershell
  & $cli web-pixels-compare --json '{"before":{"path":"C:\\Work\\1c-ref-copy\\ref-main.png"},"after":{"path":"C:\\Work\\clone-shots\\our-main.png"},"tolerance":16,"common_area":true}'
  ```
- [ ] Записать в журнал замеров: дата, билд 1С, размеры PNG, `tolerance`, `difference_fraction`, `changed_bounding_box`, `layout_similarity`, `perceptual_similarity`. `tolerance` 8–24 подобрать под сглаживание шрифтов; `common_area: true` — если размеры отличаются непринципиально.

**F. PE-инвентаризация бинарников 1С (Deep; только личное исследование)**
- [ ] `& $cli --deep core-target-triage --json '{"path":"C:\\Program Files (x86)\\1cv8\\8.3.27.1936\\bin\\1cv8.exe"}'`
- [ ] `native-pe-resources-list` (версия/манифест/ресурсы), `native-library-calls-list`, `native-offered-symbols-list`, `app-folder-explain` — по `1cv8.exe` и ключевым DLL (`mngbase.dll`, `backend.dll`, `config.dll`, `frntend.dll`).
- [ ] Результаты использовать только как заметки/факты. Ресурсы, иконки, строки, картинки и тексты 1С в репозиторий **не переносить**.

## 8. Ограничения, риски, правовая рамка

- **Craft Anything — early alpha.** UIA-тулы проверены авторами на WinForms-окне (см. `docs/tool-status.md`), не на 1С; `native_window_capture` в аудите авторов не исполнялся. Всё, что не измерено на 1С, — гипотеза; в наших документах помечаем `modeled`.
- **Не копировать чужое.** Код Craft Anything — MIT/Apache-2.0, но бренд/логотипы ArtCraft — товарные знаки (не покрыты лицензией, форкам предписано их убрать), шрифты в `assets/fonts` — OFL, иконки Lucide — со своей лицензией. Мы не берём из Craft Anything ни `assets/`, ни `docs/brand/`, ни `docs/images/`, ни тему оформления. Из 1С не копируем иконки, шрифты, картинки, звуки, ресурсы `.res`, тексты интерфейса; воспроизводим только поведение и раскладку по замерам в рамках личного использования (см. `DISCLAIMER.md`).
- **Безопасность.** `native_window_capture`, `runtime_ui_walkthrough_record` запускают/меняют процессы; `--allow-run` снимает подтверждения — применять только на копии/стенде. Clean room не изолирует ОС; Deep-режим тем более.
- **AI-часть не нужна**: `chat`/`rebuild`/`ai` в наших задачах не используются и не проверялись.
- **Никаких изменений в репозиторий 1С-ассетов**: единственный файл этого обзора — данный документ.

## 9. Следующие шаги

1. [ ] Скачать `craft-anything-0.7.0-windows-x64-portable.zip` в Temp, сверить SHA-256 по `SHA256SUMS.txt`, распаковать, выполнить `--version`, `commands`, `capabilities`.
2. [ ] На запущенной `1cv8t` (или копии `1cv8` 8.3.27.1936) выполнить `runtime-ui-read` и сохранить JSON; оценить глубину UIA-дерева. Это главный тест применимости (ожидание: дерево мелкое или пустое).
3. [ ] Сделать эталонные PNG ключевых экранов (конфигуратор: дерево метаданных, форма, редактор модуля; предприятие: список, форма документа, отчёт) через `native_window_capture --ui_tree`.
4. [ ] Если UIA полезна — снять `runtime-ui-walkthrough-record` для меню/диалогов; если нет — зафиксировать ограничение в `UI_COMPATIBILITY_RESEARCH.md` и измерять пиксельно.
5. [ ] Прогнать `web-pixels-compare` на 2–3 экранах «эталон vs `gui.exe`» и добавить цифры в `UI_COMPATIBILITY_AUDIT.md`.
6. [ ] (Опционально, Deep) `core-target-triage` + `native-pe-resources-list` по `1cv8.exe` — для инвентаризации; без переноса чужих ресурсов.

## 10. Источники (изученные файлы)

Локальная копия `storytold/craft-anything` @ `main` (v0.7.0, коммит от 19.12.2026), каталог `C:\Users\victor\AppData\Local\Temp\opencode\craft-anything`:
- `README.md`, `Cargo.toml` (`rust-version = "1.97"`), `packaging/windows/package.ps1` (состав portable zip), `AGENTS.md`;
- `docs/tools.md` (315 тулов, 17 наборов), `docs/tool-status.md` (что и на чём проверено), `docs/cli.md`;
- `crates/engine/src/tools/mod.rs`, `window_tools.rs`, `apple_runtime.rs`, `apple_runtime/native_ui_windows.ps1`, `browser_tools.rs`, `program_facts_tools.rs`, `native_formats.rs`, `database_tools.rs`, `install_tools.rs`, `process_tools.rs`, `web_common.rs`;
- `crates/engine/src/clean_room.rs`, `crates/platform/src/window.rs`, `apps/craft-anything-cli/src/lib.rs`, `tool_args.rs`, `crates/setup/src/skill.md`.
- GitHub API: `repos/storytold/craft-anything` (~33 МБ), `releases/latest` (v0.7.0), `releases/tags/v0.7.0` (Windows-ассеты).

Локальная машина: `C:\Program Files (x86)\1cv8\8.3.27.1936\bin`, `C:\Program Files (x86)\1cv8\common`, `C:\Program Files (x86)\1cv8t\8.3.18.1741\bin`, реестр `HKCR\V83.*`, записи Uninstall, `rustc --version`.
