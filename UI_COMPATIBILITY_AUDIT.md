# Сравнительное исследование интерфейса: собственная реализация и эталонная среда 1С

Дата: 2026-12-16 · ветка `agent-a` · съёмка при 1920x1080 (окно 1920x1032 над панелью
задач), кроме конфигуратора — он сравнивается при 1438x753, как и его эталон.

## Как проводилось исследование

Снимки текущей сборки были сделаны для шести экранов и сопоставлены с эталонными
изображениями:

| screen | реализация | эталон 1С |
| --- | --- | --- |
| Enterprise home | `rust_ui_audit_home.png` | `real_live_home.png` (1920x1080) |
| Document list | `rust_ui_audit_doclist.png` | `real_doc_list.png` (1920x1080) |
| Document item | `rust_ui_audit_docitem.png` | `real_doc_opened.png` (1920x1080) |
| Catalog list | `rust_ui_audit_catlist.png` | `real_ent2_list.png` (1920x1080) |
| Catalog item | `rust_ui_audit_catitem.png` | `real_ent2_after_create.png` (1920x1080) |
| Configurator | `rust_ui_audit_designer_small.png` | `designer_initial.png` (1438x753) |

Все изображения находятся в `rea-1c/evidence/`. Сравнение выполнено попиксельно
(серии цветов по строкам/столбцам, границы текста, точное совпадение цветов строк),
поэтому координаты ниже измерены, а не оценены. Файлы `clone_*` в том же каталоге
относятся к прежней C#-реализации, `real_*`/`designer_*`/`demo*` — к эталонной среде 1С,
`rust_*` — к текущей Rust-реализации.

## Fixed in this commit (kit.rs)

| screen | problem | evidence | file:line |
| --- | --- | --- | --- |
| Catalog list | Search placeholder was 8px from the box border; real 1C has 3px (text x1523 in a box at x1520) | `real_ent2_list.png` y=210 | `src/ui/kit.rs` `searchbox()` |
| All forms | Title-bar search placeholder was 24px from the border; real has 14px (magnifier at 6..12px, text x1396 in a box at x1382) | `real_live_home.png` y=15 | `src/ui/kit.rs` `searchbox_title()` |
| All forms | Form-header glyphs were left of the real ones: forward 44 vs 48, star 80 vs 88, title 112 vs 122 (relative to the form edge) | `real_doc_list.png`, `real_ent2_list.png` y=175 | `src/ui/kit.rs` `form_header()` |

`src/ui/skin.rs` needed no change: every colour/metric it declares that could be
checked against the references matched exactly (see "Verified as matching").

## Remaining findings

`gui.rs` is owned by agent-b; these are documented, not changed.

| screen | problem | evidence file | gui.rs line | proposed fix | priority |
| --- | --- | --- | --- | --- | --- |
| Shell (all) | No 1px `#C8BA6B` separator under the title bar; real has one at y=30, the реализация merges title and sections (both `#FBED9E`) | `real_live_home.png` vs `rust_ui_audit_home.png` | 3632-3641, 3691 | draw a line at `y + TITLE_H` in `TITLE_BORDER` | medium |
| Shell (all) | Shell is 152px tall instead of 155: sections border at y97 (real 99), band bottom line at y150 (real 154 `#A0A0A0`), content starts y153 (real 155) | `real_doc_list.png` | `skin.rs:38-41` (`CONTENT_Y`), 3706-3709, 3737-3740 | draw the 1px separators and set `CONTENT_Y = TITLE_H + SECTIONS_H + BAND_H + 3.0` | medium |
| Shell (all) | 1px dark frame around the client area at x=0, x=1919, y=0; the real maximized window has none | every `rust_ui_audit_*.png` | 3834-3840 | remove the viewport frame/shadow (eframe options) | low |
| Shell (all) | Title search box is 3px narrow/right: real x1382..1681 (300px), реализация x1385..1682 (298px) | `real_live_home.png` y=8 | 3652-3658 | `x + w - 238`, width 300 | low |
| Sections | Tabs differ: real has an icon at x38..63 and labels starting x79 ("Главное") / x204 ("Основная"); реализация has no icon, label x72, and an extra yellow disc at x170..194 | `real_live_home.png`, `real_doc_list.png` | 3697-3728 | draw the section icon, labels at x79/x204, drop the disc | medium |
| Sections | Tab text baseline: real y45..69 (icon) and y72..82 (label); реализация label y60..69 with underline y75 | same | 3710-3728 | move label ~10px down, icon above it | low |
| Command band | Link font 14 instead of ~13: "Номенклатура" real x85..167 (83px), реализация x87..178 (92px) | `real_doc_list.png` y=100..154 | 3744-3745 | use a 13px font | medium |
| Document list | Table is full-bleed x0..1919; real is x12..1900 (12px left margin, 20px scrollbar gutter on the right) | `real_doc_list.png` vertical lines y238-260: real 12, 229, 1900; реализация 0, 217, 1919 | 2055-2070, 2094, 2117 | shift the table 12px right, width `w - 32`, draw the vertical scrollbar | high |
| Document list | Дата column divider at x217 instead of x229 (same root cause as above: real column is 217 wide but starts at x12) | `real_doc_list.png` | 2056 | fixed by the margin change | high |
| Document list | Command bar ~6px too low: real "Создать" text y205..216 (button ~198..224); реализация y209..222 (button 204..230) | `real_doc_list.png` | 2033 (`cmd_y = top + 52.0`) | `cmd_y = top + 45.0` | medium |
| Document list | Toolbar buttons are white with black text; real fill `#F6F6F6`, label `#4D4D4D` | `real_doc_list.png` x12..88 y=215 | 2035, `kit.rs` `btn()` | add `BTN_FILL`/`BTN_TEXT` constants and pass them | medium |
| Document list | Post icon: real check spans x106..118; реализация x115..119 (smaller and right) | `real_doc_list.png` | 2038-2045 | move/scale the check | low |
| Document list | No vertical scrollbar/gutter on the right (real has 20px) | `real_doc_list.png` | 2055-2121 | draw track and thumb | medium |
| Document list | Table header is 1px high: реализация y234..261, real y235..263 | `real_doc_list.png` | 2058 | +1px | low |
| Document item | Tabular part is 6-8px too high: header real y338..365, реализация y330..357; selected row real y369..394, реализация y361..383 | `real_doc_opened.png` vs `rust_ui_audit_docitem.png` | 2257 (`tb_y = top + 148.0`), 2279 | `tb_y = top + 153.0` | medium |
| Document item | Номер and Дата are on two lines; the real form puts Номер, Дата and other fields on one row at y237..249 starting x12 | `real_doc_opened.png` | 2210-2254 | lay fields out on one row (Номер label x12/field x60, Дата next) | medium |
| Document item | Primary button is flat `#FEE216` with a `#CCAA00` border; real is a `#FFE73A -> #EDD314` gradient with a dark `#776900` border | `real_doc_opened.png` x100, y202..222 | `skin.rs:14-15`, 2205 | `PRIMARY_YELLOW ~ #F6DD27`, `PRIMARY_BORDER #776900`, or draw the gradient | low |
| Document item | Secondary buttons (Записать, Провести) are white; real `#F6F6F6` | `real_doc_opened.png` | 2206-2207 | same as the document-list button fix | medium |
| Catalog list | Table full-bleed x0..1919; real x12..1900 | `real_ent2_list.png` | 3142-3153 | same margin/scrollbar fix as the document list | high |
| Catalog list | Header has no vertical divider before "Код" at x1792; the real header does | `real_ent2_list.png` vertical lines: 12, 1792, 1900 | 3140-3153 | draw a `#CCCCCC` divider at `w - 128` | medium |
| Catalog list | Selected row is plain `#FDE68F`; real has 2px `#FACC1F` lines at y266..267 and y290..291 | `real_ent2_saved.png` | 3157-3167 | add top/bottom `FOCUS_YELLOW` lines | medium |
| Catalog list | Command bar 6px too low (same as the document list) | `real_ent2_list.png` | 3122 | `cmd_y = top + 45.0` | medium |
| Catalog item | "Записать и закрыть" is at rel y46 (real 51) and the Наименование field at rel y113 (real 120) | `real_ent2_after_create.png` text rows y51..63, y120..132 | 3235, 3266 | `by = top + 48`, field `top + 117` | medium |
| Catalog item | Header title is 16px (13px glyphs); real glyphs are 19px tall (y12..30); the "star" is a square outline instead of a star | `real_ent2_after_create.png` | 3221-3228 | 18-19px title, draw a star outline | low |
| Catalog item | Form is a minimal subset (Код + Наименование) of the real element form | `real_ent2_after_create.png` | 3206-3327 | add the remaining fields/pages | medium |
| Configurator | Nearly pixel-identical to the reference (diff = 0 everywhere except x=1424); the only gap is a missing right-edge scrollbar | `designer_initial.png` vs `rust_ui_audit_designer_small.png` | 1762-1843 (right scrollbar exists only for the properties panel) | add a scrollbar on the client's right edge | low |

## Verified as matching

Measured on the references and equal to the implementation's constants: shell fills
`TITLE_FILL #FBED9E`, `BAND_FILL #FFFFD9`; `TITLE_BORDER #C8BA6B`; `SECT_BORDER
#BCAE5F`; `HDR_FILL #F2F2F2`; `SEL_FILL #FEF2C7`; `SEL_DATE #FDE68F`;
`FOCUS_YELLOW #FACC1F`; `BTN_BORDER #B2B2B2`; `BTN_BORDER_A0 #A0A0A0`;
`TITLE_SEARCH_FILL #FDF7D7`; `GREEN #2E9D3B`; command-bar separators
`#A0A0A0`. The configurator shell (title 23, menu 22, toolbar rows, status 14)
also matches `designer_initial.png` exactly.

Not a bug: real 1C text is rendered with ClearType subpixel antialiasing (coloured
fringes) while egui uses grayscale antialiasing; glyph widths match (~26px for
"Дата" in both), so this is renderer-only.
