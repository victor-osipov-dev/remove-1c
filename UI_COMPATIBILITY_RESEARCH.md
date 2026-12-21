# Сравнительное исследование интерфейсных решений 1С: структурный справочник

Дата: 2026-12-17 · ветка `agent-a` · область: `src/ui/*` (эта ветка), `src/bin/gui.rs` (ведёт
agent-b — изменения здесь только **рекомендуются** и не применяются).

Документ фиксирует результаты сравнительного исследования наблюдаемых элементов интерфейса
эталонной среды 1С: какие элементы существуют, где расположены, как реагируют на действия,
и сопоставляет их с собственной реализацией на Rust.

## How this was measured

| source | what it gives |
| --- | --- |
| VM `agent-a` (Windows guest, 1024x768) via the `1c-vm-agents` tools | live Configurator and Enterprise sessions driven by click / key; screenshots below |
| `rea-1c/evidence/vm_ui_*.png` (this session) | step-by-step captures of the flows exercised now |
| `rea-1c/evidence/vm_agent_a_cfg1..3.png`, `vm_agent_b_*.png` | earlier live captures of the same screens |
| `rea-1c/evidence/measure_cfg_out.txt` | pixel-run measurements of the Configurator shell and tree |
| `rea-1c/REPORT.md` | full measured history (list, item, menus, picker, calendar, dialogs) |
| `UI_COMPATIBILITY_AUDIT.md` | сравнительное исследование реализации и эталонной среды при 1920x1080 и 1438x753 |
| `src/ui/designer_skin.rs` header | measured Configurator geometry and colours |

Evidence captured in this session (`rea-1c/evidence/`):

`vm_ui_00_initial.png`, `vm_ui_01_designer_open.png`, `vm_ui_02_designer_ready.png`,
`vm_ui_03_root_expanded.png`, `vm_ui_04_tree_focus.png`, `vm_ui_05_tree_down.png`,
`vm_ui_06_props.png`, `vm_ui_07_file_menu.png`, `vm_ui_08_config_menu.png`,
`vm_ui_10_ent_home.png`.

**Rule for this spec:** a position marked *measured* comes from a capture or the measurement
dumps above; anything I could not verify from a capture is marked *modeled* (taken from the
8.3 platform behavior / documentation). The guest session was driven with single clicks,
double-clicks and SendKeys; the VM has no right-click tool, so context menus are *modeled*.

## Status and priority legend

| status | meaning |
| --- | --- |
| `impl` | implemented and matches the reference behavior |
| `partial` | drawn / handled, but a structural part is missing or differs |
| `missing` | not present in the implementation |
| `modeled` | real behavior known from the platform but not re-verified from a capture in this session |
| `n/a` | out of scope (platform service, OS, etc.) |

| priority | meaning |
| --- | --- |
| `P0` | blocks normal work with a form |
| `P1` | visible structural mismatch on a main path |
| `P2` | polish / rare path |

---

# 1. Global shell (both clients)

| element | position | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| Window frame | native Windows caption | drag / min / max / close | OS caption, resizable, maximize to work area | `partial` — borderless custom caption in `gui.rs` `main()` (~6424) + title buttons 6193-6198; README notes the OS bar is a known delta | P2 |
| Working area | client rect below the caption | — | all forms are laid out in the client area; maximized window has no inner frame | `partial` — 1px dark frame around the client (UI_COMPATIBILITY_AUDIT) | P2 |
| Modal dialogs | centered over the owner form | Esc | a modal dialog blocks its owner; Esc closes only dialogs that 1C declares cancellable | `partial` — overlays are drawn in the same viewport, Esc handling is per-dialog and ad hoc | P1 |
| Message / toast | bottom-right, above the status bar | timeout 4 s | non-blocking notification, first line black, detail line blue | `impl` — `draw_toast` 4015-4054 / 6333 | P2 |

---

# 2. Configurator (`Конфигуратор`)

Live evidence: `vm_ui_02_designer_ready.png` (shell), `vm_ui_03/04/05` (tree), `vm_ui_06_props.png`,
`vm_ui_07_file_menu.png`, `vm_ui_08_config_menu.png`. Geometry below is the measured geometry
already encoded in `designer_skin.rs` (1024x768 capture, content origin).

## 2.1 Shell chrome

| element | position (client coords, 1024x768) | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| Title bar | y 0..22, h 23, `#F3F3F3` | drag | native caption: app icon x8, caption x26, min/max/close right | `impl` — `designer_skin::draw_title` 350-373 (custom caption) | P2 |
| Menu bar | y 23..44, h 22, cream `#F5F2DD` | click / Alt+mnemonic | opens the main menus; mnemonics Alt+Ф, Alt+П, Alt+К, … | `partial` — only «Файл» is clickable (`draw_menu` returns its rect, 376-386); other items are painted text only | P1 |
| Toolbar row 1 | y 45..70 | click | New/Open/Save, Cut/Copy/Paste, Print/Preview, Undo/Redo, Find/Find next/prev, Windows, Users, Help, Doc list, Info | `partial` — icons painted at measured x (`draw_toolbar` 389-444); no click handling | P1 |
| Toolbar row 2 | y 71..97 | click | Structure, Document, Data, Table, Run (configuration sub-actions) | `partial` — icons painted only | P1 |
| Toolbar search combo | x 305..455, y 49..68 | click / type | searchable drop-down of commands | `partial` — painted (`draw_search_combo` 459-501), not interactive | P2 |
| Drag grips | x 3, 3x1 dots, 7 rows, y 52 / y 78 | drag | reorders toolbar buttons | `missing` | P2 |

## 2.2 Menu bar items

Measured label x offsets (`MENU_ITEMS`, `designer_skin.rs` 68-77):

| element | position | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| Файл | x 16 | click / Alt+Ф | project + base file commands | `partial` — custom project menu (`draw_designer_file_menu` 3801-3867, rows from `designer_file_rows` 3727-3759) instead of the real menu | P1 |
| Правка | x 60 | click | Undo/Redo, Cut/Copy/Paste, Find, Select all | `missing` | P2 |
| Конфигурация | x 111 | click | open/save configuration, F7 update DB configuration, check, support, extensions, compare/merge | `missing` (opened live in `vm_ui_08_config_menu.png`; implementation has project apply via Файл) | P1 |
| Отладка | x 192 | click | Check syntax, Start debugging, Breakpoints, Debug settings | `missing` | P2 |
| Администрирование | x 245 | click | Users, Active users, Session settings, Cluster, Infobase parameters | `missing` | P2 |
| Сервис | x 360 | click | Options, 1C:Enterprise settings, tools | `missing` | P2 |
| Окна | x 412 | click | Cascade/Tile, window list | `missing` | P2 |
| Справка | x 453 | click | Help, About | `missing` | P2 |

Real menu behavior (`modeled`): a menu is a 1-column popup with icons, mnemonics, right-aligned
shortcut hints, separators, disabled (grey) items, checkmarks and submenus (`▶`). Keyboard: Alt+mnemonic
opens, arrows navigate, Enter runs, Esc closes. The implementation's popup already follows the same
dropdown metrics (`MENU_ROW_H` 29, `MENU_SEP_H` 11, see `skin.rs` 44-50) but has no submenus and no
keyboard navigation.

## 2.3 Configuration tree panel

| element | position | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| Panel header «Конфигурация» | y 99..115, h 17, `#CCCCCC` bold 11px | drag / close / pin | panel caption, close `✕` x230, pin x221 | `impl` (chrome) — `draw_panel_chrome` 518-578; close/pin not clickable | P2 |
| «Действия» band | y 116..139, h 24 | click buttons | drop-down + add/edit/copy/delete/up/down/list act on the selected tree node | `partial` — icons painted only (528-539) | P1 |
| Tree search field | x 1..249, y 140..159, h 20 | type | live filter of the tree (`Ctrl+Alt+M`); `✕` clears | `partial` — painted placeholder only (`draw_panel_chrome` 540-562); no filtering | P1 |
| Tree frame | y 160, white list area, 1px olive border | wheel | scrolls the tree; scrollbar x 233..248 | `impl` — frame 563-578, wheel 4272-4281, scrollbar `draw_tree_scrollbar` 581-663 | P1 |
| Tree rows | start y 162, pitch 19 | click | selects the row, shows its properties; keeps the expander state | `impl` — `draw_designer` 4262-4301; hit test 4510-4546 | P1 |
| Expander `+`/`−` | x 8 (+19 per level), 9x9 at row+5 | click | expands/collapses the children, **keeps selection** | `impl` — `draw_tree_row` 770-824, `tree_expander_rect` 759-766, hit 4518-4525 | P1 |
| Row icon | x 6 root, x 25 per level | — | object/group icon from the real atlas | `impl` — `tree_icon_layout` 720-746 | P2 |
| Row label | x 27 root, x 45 + 19/level | click | white-on-blue selection box with dotted focus frame | `impl` — `tree_text_x` 750-756, selection 793-823 | P1 |
| Double-click row | on label | dblclick | opens the object editor / properties for the node | `impl` — dbl detection 4527-4544 (1 s window) | P1 |
| Keyboard in tree | — | Up/Down/Left/Right/Enter/F2 | move selection, expand/collapse, open editor, rename | `missing` — no tree key handling | P1 |
| Right-click | on row | context menu | object context menu (Открыть, Свойства, Добавить, Удалить, …) | `missing` (VM has no right-click tool; `modeled`) | P2 |
| Column header / sort | top of the tree | click | sorts the tree | `missing` | P2 |
| Multi-select | — | Ctrl/Shift+click | edits several objects | `missing` | P2 |
| Drag & drop | on rows | drag | moves objects between branches | `missing` | P2 |

## 2.4 Properties palette

| element | position | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| Properties window | right workspace, x 253+, y 98+, inset 4 | open | tabbed palette with a property grid, always-on-top option | `partial` — custom panel after double-click / click (`draw_props_view`, properties hit `PropsHit` 160-190; editable model rows 2187-2479) | P1 |
| Property grid rows | 2 columns: name / value | click value | inline editors: text, checkbox, drop-down, reference picker, module editor | `partial` — `PLine` enum 60-96, custom editors (`Edit`, `Type`, `Choice`, `Check`, `Module`, `Buttons`, `Item`) | P1 |
| `F4` / двойной клик | on value | key | edit / pick the property value | `partial` — inline editing implemented (`designer_focus`), not the full 1C editor set | P1 |
| Categories / tabs | bottom or top tabs | click | «Свойства», «Реквизиты», «Формы», «Команды», «Параметры», … | `missing` | P2 |
| Filter / sort / «Только важные» | palette toolbar | click | filters the property list | `missing` | P2 |
| Property help | lower part of the palette | hover / click | description of the selected property | `missing` | P2 |

Note: `F4` sent to the tree in this session did not visibly change the workspace
(`vm_ui_06_props.png` is byte-identical in size to the previous frame), so the exact
"select → F4 opens properties" behavior is `modeled`.

## 2.5 Object editor window

| element | position | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| Editor window | centered, 500x505 in implementation | open | owned window with caption «Справочник/Документ <имя>» | `partial` — hand-drawn window 4347-4436 | P1 |
| Page list (left) | 157 wide, rows 22 | click | 15 pages (catalog) / 16 (document): Основные, Подсистемы, …, Права, Обмен данными, Прочее | `partial` — `CATALOG_PAGES` 737-741 / `DOC_PAGES` 742-746; only page 0 has fields, other pages blank | P1 |
| «Основные» fields | label x 191, input x 278 w 203 | type | Имя, Синоним, Комментарий, Представления, Пояснение | `partial` — `EDITOR_FIELDS` 748-756 painted read-only; only Имя highlighted | P1 |
| Bottom buttons | y+480 h23 w75 | click | Действия▾, Назад, Далее, Закрыть, Справка | `partial` — painted, Закрыть/close work, others not | P2 |
| Tabs / multi-window | editor tabs | click | several editors open at once | `missing` | P2 |

## 2.6 Status bar

| element | position | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| Hint line | left, y 701..717 | F1 | context hint | `impl` — «Для получения подсказки нажмите F1» (`draw_status_bar` 835-895) | P2 |
| CAP / NUM / ru panes | right: CAP 34, NUM 33, ru 25 | click | toggles the keyboard state / input language | `partial` — painted, panes not clickable | P2 |

---

# 3. Enterprise client (`1С:Предприятие`)

Live evidence: `vm_ui_10_ent_home.png`; the form measurements below were re-used from
`rea-1c/REPORT.md` and `UI_COMPATIBILITY_AUDIT.md` (1920x1080 captures `real_live_home.png`,
`real_doc_list.png`, `real_doc_opened.png`, `real_ent2_list.png`,
`real_ent2_after_create.png`).

## 3.1 Shell

| element | position (relative, from gui.rs measured comments) | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| Title bar | h 30, `#FBED9E` | drag | app caption, search box right | `impl` — 6160-6198 | P1 |
| Title search box | right: x w-238, w 300, y 4, h 22 | type / Ctrl+Shift+F | global search; magnifier at 6..12, placeholder at 14 | `partial` — painted (`searchbox_title`, kit 78-97) but not interactive; implementation is 298 wide at w-237 (6180-6185) | P1 |
| Title icons | right of the search box: bell, history, star, menu | click | notifications, history, favorites, main menu | `partial` — glyphs only (6187-6191) | P2 |
| Title separator | y 30, 1px `#C8BA6B` | — | separates title from sections | `impl` — 6166-6169 | P2 |
| Section tabs | h 68, tab0 w 142, tab1 w 137 | click | switch section («Главное», «Основная»); active tab gets the band fill and underline | `impl` — click 6225-6233/6280-6292; drawing 6219-6255 | P1 |
| Section tab icon/label | icon x 38..63, label x 79 / x 204 | — | icon above the label | `partial` — no icon, label at x72 / x204+62, extra yellow disc at x170..194 (UI_COMPATIBILITY_AUDIT) | P2 |
| Command band | h 54, `#FFFFD9`, bottom 1px `#A0A0A0` | click links | section commands / navigation links | `impl` — 6258-6274 | P1 |
| Band links | «Заказы» x18, «Номенклатура» x86 | click | open the list form | `impl` — 6269-6273, 6293-6308 | P1 |
| Content top | y 152 in implementation, y 155 in real (CONTENT_Y) | — | forms start below the band | `partial` — `skin::CONTENT_Y` 38-41; UI_COMPATIBILITY_AUDIT: real is +3 | P1 |

## 3.2 Home screen

| element | position | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| Home / desktop | full content area | — | starts with no form: recent documents, favorites, section links | `partial` — empty content when `kind` is empty (dispatch 6312-6319) | P1 |
| «Главное» content | content area | click | section commands, recent list, search | `missing` | P1 |
| Recent / favorites | lists | click | re-open documents / forms | `missing` | P2 |

## 3.3 List form template (document list «Заказы», catalog list «Номенклатура»)

Implementation: `draw_doc_list` 4554-4708, `draw_catalog_list` 5643-5729.

| element | position | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| Form header | top of content, inset 12 | click | back 12, forward 48, star 88, title 122 (20px), link w-52, menu w-30, close w-16 | `impl` — `kit::form_header` 145-163; close handled 4716-4717, 5308-5318 | P1 |
| Command bar | y top+52 (implementation), real ≈ top+45 | click | Создать, post, search, filter, Еще | `partial` — `cmd_y = top + 52.0` 4558 / 5647; UI_COMPATIBILITY_AUDIT: 6 px too low | P1 |
| «Создать» button | x 12, w 77, h 26 (doc list) / w 92 (catalog) | click | creates a new item and opens the item form | `impl` — 4559-4560, create 4673-4676; catalog 5648-5649, 5704-5710 | P1 |
| Post icon button | x 98, w 30 | click | posts the selected document (green check icon) | `impl` — 4561-4574, 4677-4684; catalog 5651-5664 | P1 |
| Search field | right: x w-400, w 238, h 26 | type / Ctrl+F / Esc | live filter, `✕` clears | `impl` for doc list — `search_field` kit 102-143, keys 1798-1829, clear 4654-4659; catalog list is painted only (5661) | P1 |
| Magnifier button | right: x w-162, w 21 | click | opens the advanced search | `partial` — painted, no action (4574, 5662) | P2 |
| Filter «▽▾» | right: x w-131, w 41 | click | filter dropdown (period, find, advanced, history, cancel) | `impl` for doc list — `draw_filter_menu` 5858-5928, opened 4662-4666; catalog painted only (5663) | P1 |
| «Еще ▾» | right: x w-80, w 60 | click | dropdown of list commands | `impl` — `DOCLIST_MENU` 819-847, `draw_menu` 5933-6061, open 4667-4672 | P1 |
| Table header | h 28, `#F2F2F2`, bottom 1px `#A0A0A0` | click column | sort by column; divider between Дата and Номер at 217 | `partial` — 4582-4595; sorting not handled | P1 |
| Table body | rows pitch 28 (doc) / 29 start (implementation), 28 (catalog) | click | selects the row; focused Дата cell gets `#FDE68F` + `#FACC1F` border | `partial` — selection 4601-4623, 4685-4704; catalog 5679-5717 | P1 |
| Row icon | x 10, 16x14 | — | document icon + green posted check | `impl` — 4625-4638; catalog 5693-5695 | P2 |
| Row text | date x 36, number x date_w+10 | — | formatted values | `impl` — 4639-4640 | P2 |
| Row separator | 1px `#E6E6E6` | — | between rows | `impl` — 4642-4645 | P2 |
| Double-click row | on row | dblclick | opens the item form | `impl` — dbl detection 4688-4704 (450 ms / 1 s) | P1 |
| Vertical scrollbar | right 20 px gutter, table ends at w-20 | wheel / drag | scroll the list | `missing` — table is full-bleed x0..w (UI_COMPATIBILITY_AUDIT) | P1 |
| Table left margin | real x 12 | — | table starts 12 px from the window edge | `missing` — starts at x0 (4583, 5668) | P1 |
| Column resize / reorder | header edges | drag | resize columns, persist order | `missing` | P2 |
| Context menu | row | right-click | open, copy, mark for delete, … | `missing` (`modeled`) | P2 |
| Keyboard navigation | list | Up/Down/Home/End/PgUp/PgDn/Enter/Ins/Del/F2 | move, open, create, delete, edit | `partial` — only Delete in catalog list (1789-1797) and doc search keys; no general navigation | P1 |

## 3.4 Item form template (document «Заказы», catalog element «Номенклатура»)

Implementation: `draw_doc_item` 4710-5446, `draw_catalog_item` 5731-5852.

| element | position | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| Form header | inset 12 | click | same header as the list; `✕` closes (asks to save when dirty) | `impl` — 4715-4717; close 5308-5318 | P1 |
| «Провести и закрыть» | x 12, w 160, h 26, yellow gradient border `#776900` | click | validates, posts and closes | `impl` action 5326-5335; style flat 4730 (`PRIMARY_YELLOW/#CCAA00`) | P1 |
| «Записать» | x 182, w 83 | click | writes without closing; marks dirty off | `impl` — 4721, 5336-5340 | P1 |
| «Провести» | x 286, w 83 | click | posts | `impl` — 4722, 5341-5345 | P1 |
| «Еще ▾» | right x w-80, w 60 | click | item command menu (post/close, write, reread, copy, mark, delete, post, unpost, show in list, edit form, help) | `impl` — `DOCITEM_MENU` 849-863, 5320-5325 | P1 |
| Button shadow | 1px `#D2D2D2` below buttons | — | bottom shadow line | `impl` — 4723-4728 | P2 |
| Номер label/field | label x 12 y+86, field x 60 y+82 w 101 h 25 | click / type / Enter | edit, Enter commits, Esc cancels | `impl` — 4736-4748; keys 1859-1904 | P1 |
| Дата label/field | label x 12, field x 57 y+116 w 188 h 25 (focus: y+113 h 31, 2px `#FACC1F`) | click / type / Enter | edit date, Enter commits; calendar glyph at field right-20 | `impl` — 4749-4779; keys 1859-1904 | P1 |
| Calendar button | 10x10 at field right-20 | click | opens/closes the calendar popup | `impl` — 4774-4779, 5381-5389 | P1 |
| Tabular toolbar | y top+148 (real ≈ +153) | click | Добавить, +, up, down, search, magnifier, Еще | `partial` — 4782-4796; tb_y offset per UI_COMPATIBILITY_AUDIT | P1 |
| «Добавить» | x 12, w 83, h 26 | click | adds a line and focuses it | `impl` — 4783-4784, 5346-5350 | P1 |
| «+» / up / down | x 96 w 21, x 117 w 30, x 147 w 29 | click | add, move line up/down | `partial` — only add is wired; up/down painted only | P2 |
| Tabular search | right x w-349, w 238 | type | live filter of lines | `impl` — 4791-4792, keys 1833-1857 | P1 |
| Table header | h 28, columns N 96 / Номенклатура rest / Цена 137 / Количество 116 / Скидка 116 / Сумма 137 | click | sort / select column | `impl` drawing 4805-4831; no sort | P2 |
| Table rows | h 28, selected `#FEF2C7`, focused cell `#FDE68F`, white interior while editing | click | select line + column focus; F2 / typing edits | `impl` — 4834-4933; edit model 1910-1983 | P1 |
| Cell editor | in-cell, blue `#536AC2` selection, white text | type / Enter / Tab / Esc | edit, commit + advance, cancel | `impl` — 1868-1965; commit 1696-1737 | P1 |
| Sum column | editable plain field | type | **no auto-recalculation** (verified live) | `impl` — comment 1699-1701 | P2 |
| Horizontal scrollbar | below rows | wheel / drag | scroll wide table | `missing` | P2 |
| Tabular context menu | row | right-click | add/copy/delete/move/sort | `partial` — `TABULAR_MENU` exists (865-881) via Еще only | P2 |

## 3.5 Date calendar popup

Measured live (VM agent-a) and encoded in `gui.rs` 5038-5306, geometry `calendar_rect` 1035-1040,
`year_list_rect` 1044-1049; colours in `skin.rs` 25-35.

| element | position | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| Popup | 361x249 at (x+76, content top+154) | outside click | modal for clicks; closes on outside click | `impl` — 5243-5306, modal 6139-6153 | P1 |
| Left month pane | 108 wide, 2x6 cells 54x31 | click month | selects month, keeps the year | `impl` — 5086-5105, 5268-5273 | P1 |
| Right day grid | 7x35 columns, rows 31 | click day | writes `DD.MM.YYYY 0:00:00`, marks dirty, closes | `impl` — 5120-5180, 5274-5288 | P1 |
| Weekday header | Пн..Вс, weekends orange | — | `#FF4A00` for Сб/Вс | `impl` — 5107-5119 | P2 |
| Year header | left, year + triangle | click | opens the floating year list | `impl` — 5071-5073, 5259-5263 | P1 |
| Month header | right, month + triangle | click | focuses the month pane | `partial` — toggles `cal_month_focus` only (5264-5267) | P2 |
| Year list | 109x238, centered on the year cell (extends 103 px above) | click year | picks the year and closes the list | `impl` — 5187-5241, 5248-5258 | P1 |
| «Сегодня» | left pane, bottom band | click | sets today and closes | `partial` — implemented but marked *modeled* (5290-5304) | P2 |
| Keyboard | — | arrows / PgUp / PgDn / Enter / Esc | move days/months, pick, close | `missing` — only Esc (1773-1787) | P2 |

## 3.6 Choice picker (Номенклатура) and «Показать все»

Picker: `gui.rs` 4940-5036, 5397-5418. «Показать все» dialog: 5537-5641.

| element | position | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| Picker popup | opens **upward** above the cell, 318 wide, border `#666666` | type | filters the catalog as you type | `impl` — 4948-5019 | P1 |
| Empty-on-entry area | 31 px blank section | — | no hints, no items before typing | `impl` — 4962 | P1 |
| Hints | when no match: «нет в списке», Показать все, (создать) | click links | create or show all | `partial` — painted 4975-4998; links not clickable except footer | P2 |
| Item rows | 29 px, white, dark text | click | picks the item | `impl` — 5010-5019, 5405-5418 | P1 |
| Selected row | `#FACC1F` | arrow keys | live filtered list highlights the selection | `impl` (differs from the undecorated live picker note) — 5013-5016 | P2 |
| Footer | separator `#B3B3B3`, «Показать все» link, `+` button | click | opens the full dialog / creates | `partial` — link 5397-5404; `+` not clickable (5032-5035) | P1 |
| «Показать все» dialog | 546x598, border `#A5A5A5` | — | catalog list with toolbar and table | `partial` — 5537-5641: toolbar/table painted, only close/Выбрать/Создать/row select work | P1 |
| Dialog toolbar | Выбрать (primary), Создать, +, search, magnifier, Еще | click | choose/create/filter | `partial` — 5551-5564 | P1 |
| Dialog table | Наименование / Код, header 30, rows 29 | click | select row; zebra rows; selected `#FDE68F` + `#FACC1F` top/bottom | `impl` — 5565-5599, 5633-5638 | P1 |
| Nav buttons | bottom-right 4 x 24x33 | click | first/prev/next/last | `missing` — painted only 5601-5604 | P2 |

## 3.7 Dropdown menus and dialogs

| element | position | action | expected behavior | our implementation status | priority |
| --- | --- | --- | --- | --- | --- |
| «Еще» menu | below the button, right-aligned, row 29, sep 11 | click / hover | items with icons, hints, disabled state, separators, scroll arrows when overflowing | `impl` — `draw_menu` 5933-6061, `menu_rect` 942-956, scroll 6124-6135 | P1 |
| Menu submenu | `▶` row | hover | opens the child menu | `partial` — `▶` painted, no submenu (6004-6012) | P2 |
| Menu keyboard | — | arrows / Enter / Esc | navigate, run, close | `partial` — only Esc (1740-1749) | P2 |
| Filter dropdown | 343x161, right-aligned, y cmd+19, first row `#FACC1F` h30 | click | period, find, advanced search, history, cancel | `impl` — 5858-5928 | P1 |
| Close confirmation | 340x150 centered, `#A5A5A5` border, Да yellow w69 h27 | click | «Данные были изменены. Сохранить изменения?» Да/Нет/Отмена | `impl` — 5449-5498; Esc closes but live ignores Esc per comment 1760-1768 | P1 |
| Delete confirmation | 371x156, blue `?` circle, Да/Нет | click | «Пометить "…" на удаление?» | `impl` — 5500-5535; Esc ignored (1770-1772) | P1 |
| Path prompt (designer) | 560x142 centered | type / Enter / Esc | open/save a project file | `impl` (implementation-specific) — 3869-3956, keys 4160-4177 | P2 |
| Apply confirmation (designer) | 340x150 | click | apply the configuration to the DB | `impl` (implementation-specific) — 3961-4010, 4461-4470 | P2 |

---

# 4. Keyboard map (real 1C → implementation)

| context | key | real behavior | our implementation status |
| --- | --- | --- | --- |
| any menu | Esc | close the menu | `impl` menu only (1740-1749) |
| list | Ins / F9 / F2 / Del / Shift+Del / F5 | create / copy / edit / mark delete / delete / refresh | `partial` (only catalog Del, 1789-1797) |
| list search | Ctrl+F, Esc | focus search, clear | `impl` doc list (1813-1822) |
| item form | Ctrl+S | write | `partial` (designer only, 4199-4200) |
| tabular part | Ins / F2 / Del / Ctrl+Shift+Up/Down | add / edit / delete / move | `partial` (Tab/Enter/F2/Esc, 1953-1965) |
| picker | F4 / Alt+Down | open the choice list | `missing` |
| calendar | arrows / PgUp / PgDn / Enter | navigate / pick | `missing` |
| tree | arrows, +, -, *, Enter, F2 | navigate / expand / open / rename | `missing` |
| configurator | F7 | update DB configuration | `missing` (project apply exists in the Файл menu) |
| configurator | F4 | properties of the selected object | `modeled` (no visible change in this session's `vm_ui_06_props.png`) |
| configurator | Ctrl+N/O/S | new / open / save project | `impl` in the project menu model (4150-4155) |

---

# 5. Focus model

| rule | real 1C | our implementation |
| --- | --- | --- |
| Tab order | follows the visual order of the form controls; Tab into a table moves cell by cell and wraps to the next row | `partial` — implemented for the tabular part (`advance_focus` 1669-1694), not for the whole form |
| Focus ring | yellow `#FACC1F` 1-2 px on the focused control; dotted frame on the focused tree row | `impl` for table cells and tree selection; `partial` for fields |
| Active field | blue-selected text `#536AC2` with white text while editing | `impl` (4739-4748, 4766-4771, 4868-4879) |
| Modal dialogs | own focus scope, Tab cycles inside, Esc per dialog | `partial` — overlays share the viewport, focus is ad hoc |
| Search field | click focuses; Esc clears and keeps focus | `impl` doc list (1813-1822) |

---

# 6. Top structural gaps (summary)

1. **Configurator menus and toolbars are painted, not functional** (only «Файл» works). The real
   Configurator is menu-driven: Конфигурация (F7 update), Правка, Отладка, Администрирование,
   Сервис. *P1*
2. **Enterprise list forms lack the table margin/scrollbar** and the command bar is 6-7 px too
   low; the list has no keyboard navigation or context menu. *P1*
3. **Item forms only partly follow the real edit model**: fields are editable one by one, but
   there is no full Tab order, no picker on F4, no calendar keyboard navigation, no validation
   messages. *P1*
4. **Shell metrics are 3 px short** (`CONTENT_Y` 152 vs 155) and the section tabs lack the
   measured icon/label placement. *P1/P2*
5. **Properties palette is a custom panel**, not the real tabbed property grid with categories,
   filter and help. *P1*
6. **No right-click context menus anywhere** (tree, list, table, fields). *P2*
7. **Dialogs are in-viewport overlays**, not real modal windows; focus and Esc behavior differ
   per dialog. *P1*
8. **Toolbar/search/title controls are non-interactive decorations** in several places
   (configurator toolbar, title search, magnifier, filter in catalog list). *P1*

---

# 7. Recommended `gui.rs` changes (agent-b owns the file)

Line numbers are from `src/bin/gui.rs` at `24e6bee`. None of these are applied on this branch.

| # | area | change | lines | priority |
| --- | --- | --- | --- | --- |
| 1 | Shell metrics | make the sections border land at y 99 and the band separator at y 154 (real), i.e. draw explicit 1px lines and set `CONTENT_Y = 155` (skin) | 6234-6237, 6265-6268; `skin.rs` 38-41 | P1 |
| 2 | Title search | box at `x + w - 238`, width 300 (real x1382..1681 at 1920) | 6180-6185 | P2 |
| 3 | Sections | draw the section icon at x 38..63, labels at x 79 / x 204, drop the yellow disc | 6219-6255 | P2 |
| 4 | Band links | 13 px font (real label 83 px wide, implementation 92) | 6272-6273 | P2 |
| 5 | Doc list table | 12 px left margin, width `w - 32`, 20 px right scrollbar gutter, Дата divider at 229 | 4580-4646 | P1 |
| 6 | Catalog list table | same margin/scrollbar; header divider before «Код» at `w - 128` | 5665-5698 | P1 |
| 7 | List command bar | move from `top + 52.0` to the measured `top + 45.0` (verify on the guest first) | 4558, 5647 | P1 |
| 8 | Secondary buttons | use `skin::BTN_FILL` / `skin::BTN_TEXT` (`#F6F6F6` / `#4D4D4D`) instead of white/black | 4560, 4562, 4574-4578, 5649-5664, 4731-4733, 5781-5783 | P1 |
| 9 | docItem tabular top | `tb_y = top + 153.0` (real header y338, implementation y330) | 4782 | P1 |
| 10 | docItem fields | verify whether Номер/Дата are one row (UI_COMPATIBILITY_AUDIT) or two lines (live note in the code); current code uses two lines | 4736-4771 | P2 |
| 11 | Primary button | draw the `#FFE73A → #EDD314` gradient with `#776900` border (or use the new `kit::btn_primary`) | 4730, 5761-5779, 5449-5467 | P2 |
| 12 | Catalog selected row | add 2px `#FACC1F` lines top/bottom of the selected row | 5679-5692 | P2 |
| 13 | List row double-click | keep, but also open on Enter for the selected row | 4685-4704 | P2 |
| 14 | Enterprise frame | remove the viewport frame/shadow in the eframe options | `main()` 6424+ | P2 |
| 15 | Designer workspace | draw a scrollbar on the right edge of the workspace | 4313-4342 | P2 |
| 16 | Picker `+` button | wire the `+` button in the picker footer to create an item | 5032-5035 | P2 |
| 17 | Menu submenu | open a submenu for `▶` rows | 6004-6012 | P2 |

---

# 8. Changes made on this branch (`src/ui/*`)

| file | change | why |
| --- | --- | --- |
| `src/ui/skin.rs` | added `BTN_FILL` `#F6F6F6` and `BTN_TEXT` `#4D4D4D` (measured secondary-button colors from UI_COMPATIBILITY_AUDIT) | the implementation painted secondary buttons white/black; gui.rs can now pass the measured values without hard-coding them |
| `src/ui/kit.rs` | added `btn_secondary()` and `btn_primary()` helpers built on the measured constants | one place for the two standard 1C button styles; `btn()` keeps its generic signature |
| `src/ui/designer_skin.rs` | added unit tests for the tree geometry helpers and the sprite atlas | locks the measured layout (text indent per level, expander alignment, atlas bounds) so future edits cannot silently drift |

`src/bin/gui.rs` was **not** touched (agent-b owns it).

---

# Appendix: evidence index

| file | contents |
| --- | --- |
| `vm_ui_02_designer_ready.png` | Configurator shell, configuration tree |
| `vm_ui_03_root_expanded.png` | tree after expander click |
| `vm_ui_04_tree_focus.png` | tree focused with the mouse |
| `vm_ui_05_tree_down.png` | selection moved with Down |
| `vm_ui_06_props.png` | after F4 (no visible workspace change) |
| `vm_ui_07_file_menu.png` | «Файл» menu open |
| `vm_ui_08_config_menu.png` | «Конфигурация» menu open |
| `vm_ui_10_ent_home.png` | Enterprise home after launch |
| `vm_agent_a_cfg1..3.png` + `measure_cfg_out.txt` | measured Configurator shell/tree geometry |
| `REPORT.md` | measured list / item / menu / picker / calendar / dialog history |
| `UI_COMPATIBILITY_AUDIT.md` | implementation-vs-real audit with file:line references |
