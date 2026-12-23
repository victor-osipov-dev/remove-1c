# PERF_AUDIT — GUI responsiveness on real accounting bases

Audit snapshot: `src/bin/gui.rs` mtime `2026-12-19 14:40:47`, 10,220 lines, sha256 prefix `D08B8C290E736D23`.
The working tree was being edited concurrently (background loader, launcher, work-dir snapshot landed during the audit).
Line numbers below are pinned to that snapshot; function names are the stable anchors. Estimates are order-of-magnitude desktop numbers, not profiled timings — measure on the target machine.

Bases inspected: `.dt` 877,868,494 B; `1Cv8.1CD` 1,465,991,168 B. Real-base shape (CHECKLIST.md:25,27): 2,702 metadata objects
(485 catalogs, 313 documents, 894 information + 92 accumulation registers = 1,784 enterprise commands; 918 other/preserved objects),
2,642 forms with parsed layouts (61,132 elements, ~2,433 form modules), 31,871 catalog items, 625 documents, 109,599 information-register records, 874 object rows.
CHECKLIST records ~40 s for the full `.dt` import.

## 1. Startup / loading

Current flow changed during the audit: `App::default` no longer loads synchronously. `src/bin/gui.rs:1829` calls `start_loading` (`:1952-1985`),
which spawns a thread for `Session::open_dt_config` / `open_dt` / `open_base`; `draw_loading` (`:1990-2117`) polls it with `request_repaint_after(40ms)`.
When the result arrives, `initialize` (`:2122-2222`) runs on the UI thread; `ui` (`:9405`) only paints the spinner while `loading.is_some()`.
Designer `.dt` opens metadata only (`open_dt_config`, `:1966`, `api.rs:308-315`). **Directory/1CD bases in designer mode still call `Session::open_base` (`gui.rs:1971`) and load all data.**
`open_base` has no designer variant: `api.rs:286-294` -> `core/persist.rs:389-393` (`load_configuration`, `derive_physical_mapping`, `load_with_mapping`).

What dominates the load:
- `.dt` full (`open_dt`, `api.rs:298-305`): `load_dt_database` (`meta/loader.rs:2045-2059`) runs `load_dt_plans` (reads/decompresses Config+Params, parses every metadata file at `:2129-2206`), then seeks to 0 and `load_dt_db` (`core/dt_load.rs:453-493`) streams the entire dump again (`read_database`) and builds all rows (`build_dt_db`, `:499-1003`). Two full dump passes. Phase timers already exist (`loader.rs:2080,2200,2364,2414,2431`; `dt_load.rs:491,997-1001`).
- `.dt` designer metadata (`load_dt_plans`, `loader.rs:2073-2443`): thousands of raw-DEFLATE inflates + V8 parses (`decode_config_file`, `:1365-1394`, `parse_v8_json`, `:125-292`). `.0` form-layout payloads are inflated/decoded in `process_config_entry` (`:1396-1431`) and then inflated + V8-parsed **again** for layouts in `extract_layout_module` (`:1433-1448`, `:2317-2372`), keeping all 61k elements in `Configuration`. No table rows, but still heavy CPU and memory; layout parsing is duplicated.
- `1CD` (`Cd1File::open`, `storage/cd1.rs:449-451`): `std::fs::read` loads the whole 1.46 GB file into a `Vec<u8>` first. `table_rows` (`:544-556`) reads and **copies** the whole table data object — the comment at `:597-599` says the CONFIG blob object alone is ~557 MB. `load_config_files` (`loader.rs:1322-1360`) then decodes every CONFIG row, and `read_blob_data` (`cd1.rs:601-637`) rebuilds the blob page list per call. `load_with_mapping` (`persist.rs:189-379`) scans every catalog/document/tabular/register table and decodes all fields. Expect multi-second stop and >2 GB peak RAM.
- UI-thread tail after loading (`initialize`): applies a saved/work-dir project (`gui.rs:2148-2165`, `apply_to_db`), parses and applies `data.snapshot` (`:2167-2175`), re-opens a work project (`:2208-2213` -> `open_project_path` `:5451` -> `adopt_project` `:5391` -> `to_configuration`), and always calls `persist_data_snapshot` (`:2222,2227-2236` -> `snapshot_data` serialises the entire DB, `core/snapshot.rs:484`, writes temp+rename `:1171-1202`). For a 100k-record base this is hundreds of ms to seconds of frozen UI right after the spinner disappears.
- First designer frame: `ensure_project` (`gui.rs:5359-5364`) calls `ConfigModel::from_configuration`, which V8-serialises **all 2,702 objects** (see §4). This runs inside `draw_designer` (`:6547`) and freezes the first real frame.

## 2. Per-frame work (every repaint / input event)

`App::ui` is the root eframe `App::ui` (`gui.rs:9405`). Painting on `ui.painter().clone()` is fine; no missing `CentralPanel` is involved. Repaints are input-driven (no 60 fps loop); loading and toast request repaints (`:2009,2116`; `draw_toast:6313`), so a temporary repaint while a toast is visible is cheap. The cost is that **every mouse move/scroll/click/key rebuilds the expensive content below**.

- **Enterprise command band — P0 for real bases.** With `sel_tab == 1`, `ui` (`gui.rs:9595-9615`) calls `p.layout_no_wrap(title.clone(), ...)` for **all 1,784 commands** every frame to compute widths, then calls `text` and clones all commands into `command_rects`. Only ~15 links fit on screen. That is ~1,784 text shapings + clones per frame (tens to 100+ ms/frame est.) whenever the "Основная" tab is active. `enterprise_commands` itself is built once (`:2201`, recomputed on `enter_enterprise_mode` `:5819`), so it is not the recomputation problem; the uncached layout/draw is.
- **Catalog list — P0.** `draw_catalog_list` (`gui.rs:8097`) calls `catalog_rows()` (`:8133`), which clones description+code of **all** catalog items (via `gui.rs:2348-2363`; otherwise `ListForm::rows` is already populated at open). It then loops over every row and calls `text` twice with no clipping/scroll virtualisation (`:8133-8155`). For a 31,871-item catalog that is ~64k galleys + ~64k shapes per frame (hundreds of ms to seconds est.). `draw_doc_list` (`:6941`, builds all rows `:6990-6991` and draws all) and `draw_register_list` (`:8329`, `filtered_rows()` every frame `:8355`, draws every row/cell `:8381+`) have the same no-virtualisation pattern.
- **Register list filter.** `ListForm::filtered_rows` (`forms/runtime.rs:1075-1091`) re-runs filtering/sorting every call; `row_matches` (`:1101-1114`) lowercases `filter`/`search` per row. Called each frame from `draw_register_list:8355` and is O(rows) allocations on top of drawing all rows.
- **Designer properties — P0 on preserved objects.** `draw_designer` calls `draw_props_view` every frame; `draw_props_view` calls `designer_props_lines(&pkey)` (`gui.rs:5002`) and sums heights (`:5039`). For `NodeTarget::PreservedObject` `model_props_lines` calls `preserved.to_metadata()` (`:3517`); `PreservedAttribute` `:3579`; `PreservedTabular` `:3633`; `PreservedTabularAttribute` `:3680`; `PreservedForm` `:3733`; `PreservedFormElement` `:3803`. `to_metadata` (`designer/model.rs:353-356`) parses the whole object's V8 text — including **all its forms, modules and layout elements** — on **every frame**, then rebuilds `Vec<PLine>` cloning attributes/forms/module source. For a form with thousands of elements or a large module this is tens to 100+ ms per frame. `PreservedForm`/`PreservedFormElement` also iterate all elements to find one (`:3733-3803` range).
- **Props click data.** Even when nothing is clicked, `draw_props_view` clones every field value into `hit.fields` (`:5103`) and **clones the entire module source** (`:5130`) each frame. `draw_props_view` also searches `rows` linearly for the label (`:4997-5000`).
- **Designer tree.** `draw_designer:6601` calls `designer_rows` (`:2954`), rebuilt from scratch each frame; it filters all 2,702 objects once per kind (`:2990-2991`) and, for expanded branches/objects, `push_object_rows` (`:1139`) allocates/clones every visible child row (objects, attributes, tabular sections, forms, form elements `:1256`). With all branches expanded this is thousands of `DRow` allocations per frame; visible culling only happens at paint time (`gui.rs:6601+`).
- **Generic item form — P1.** `draw_generic_item` (`gui.rs:8783`) builds `fields: Vec<(String,String)>` by cloning/converting every field and calling `model.find_element_named` + `element_visible` per field (`:8809-8818`), **clones all tabular rows** (`:8820-8824`), and then draws all cells via `to_1c_string`. Every frame with layout_geometry, it calls `render_layout(800,600)` (`:8868`) which builds `RenderElement` clones for **all visible elements** (`forms/mod.rs:225-255` -> `visible_elements` `:194-211`), only to `.filter(Button).take(8)` (`gui.rs:8868-8876`). Large forms/tables make each repaint heavy.
- **Minor / not a problem.** `draw_query_constructor` (`:8648`), `draw_messages_window` (`:8581`) and `draw_debug_window` (`:8447`) early-return when closed. Messages open formats 200 log rows per frame (`:8581+`) — acceptable, cache if left open. `handle_keys` (`:2691`) clones the small event vector once per frame in the taken branch; fine. `draw_toast` requests one repaint at expiry; fine.

## 3. Clicks and keyboard stalls

- `try_commit_focus` (`gui.rs:4131`) commits any focused property on **every click outside the field** (`handle_props_click:4979`, tree/actions clicks `draw_designer:6869,6898`, Actions button `:6838`) and on Enter (`:6527`). On `Ok(())` it unconditionally calls `refresh_project_view` (`:4316-4320`), even when the text is unchanged or the field fell into the `_ => Ok(())` arm. Each commit therefore does the full all-object rebuild in §4 synchronously on the UI thread (est. 0.5–3 s on the accounting configuration).
- Same full rebuild from `apply_type_change` (`gui.rs:4443`), `apply_form_kind_change` (`:4461`), and `handle_prop_action` (`:4870` in the pinned snapshot, e.g. Add/Remove attribute/tabular/form element). `set_preserved_object_synonym` (`designer/editor.rs:219-237`) additionally decodes and re-encodes the whole preserved object once before that rebuild; `update_preserved_object` (`designer/model.rs:1586-1610`) does the same for every preserved edit.
- Keyboard: typing itself only appends to buffers; no per-keystroke refresh. But in `handle_keys` (`gui.rs:2691`), `tab_search_focus` calls `clamp_line_sel` (`:2818`) every frame, which runs `tab_search_matches` (`:2563`) over all table rows/cells; ArrowDown in the picker calls `picker_matches` (`:2935`), cloning all catalog rows and lowercasing each. Ctrl+Z/undo/other expensive paths were not found in the audited handlers.
- Opening a list: `enterprise.openSection` (`api.rs:634-655`) synchronously runs `ListForm::open` -> `ListForm::refresh` (`forms/runtime.rs:957-1035`), which clones every item's attrs and builds a `BTreeMap` of values per row for all 31,871 items before the first paint. On a click this is a visible freeze.
- Launching Enterprise from designer: `launch_enterprise` clones the entire `ConfigModel` (`gui.rs` around 5800) and runs `Session::from_model` / `apply_to_db` synchronously.
- Project file open/save: `open_project_path` (`gui.rs:5451`) -> `Project::open` parses every hex-encoded preserved/source V8 blob (`designer/model.rs:368-383`), then `adopt_project` (`:5391-5392`) calls `to_configuration` (parses all 2,702 again); `save` hex-encodes every raw blob (`model.rs:2491-2499`), doubling size. Both block the UI.

## 4. `ConfigModel::to_configuration()` / refresh cost

- `PreservedObject` (`designer/model.rs:331-357`) stores only canonical V8 text `raw`; `from_metadata` calls `object_to_v8` (`meta/extension.rs:751-765`) + `v8text::write` (`meta/v8text.rs:320-350`); `to_metadata` calls `v8text::parse` (`:157-170`) + `object_from_v8` (`extension.rs:767-797`). Forms/layouts/modules are inside that V8 (`form_to_v8` `extension.rs:598-615`, `layout_to_v8` `:617-653`, `layout_from_v8` `:655-721`): 2,642 forms, 61,132 elements, all modules.
- `ConfigModel::from_configuration` (`model.rs:2241-2320`) snapshots **every** object to V8 at first designer frame: 1,784 `source_objects` (`:2253,2267,2285,2300`) + 918 `preserved_objects` (`:2313`).
- `ConfigModel::to_configuration` (`model.rs:2337-2438`): `sources` does `filter_map(|p| p.to_meta())` for all 1,784 source objects (`:2339-2343`), `source_for` linearly searches `sources` for every catalog/document/register (`:2344-2348`, O(N²) name comparisons), then clones their tabular sections/forms/modules, and `for preserved` calls `to_meta()` on all 918 (`:2426-2430`). **Net effect: every refresh decodes all 2,702 objects, including all 2,433 form layouts and 61k elements, and builds a fresh `Configuration`.** It does not call `v8text::write` on all forms; the textual re-encode happens only for the edited preserved object in `update_preserved_object`, which then is decoded again by the refresh. So updating one property effectively re-processes every form/layout in the base.
- `refresh_project_view` (`gui.rs:3886-3896`) assigns the fresh config. Called from `try_commit_focus` Ok, `apply_type_change` `:4443`, `apply_form_kind_change` `:4461`, `handle_prop_action` `:4870` (pinned snapshot), add/delete object (`:3960,4004`), and again after every commit. `ensure_project` / `adopt_project` (`:5361,5392`) pay `from_configuration`/`to_configuration` on first designer frame and project open.

## 5. Prioritised fixes

**P0 — restore interactivity on the real base**
1. Command band (`ui`, `gui.rs:9595-9615`): precompute widths once per configuration change (or a `Vec<Galley>`/galley cache); clip to the band and shape/draw only commands intersecting the visible `x` range; keep `command_rects` only for visible ones. Target: <= ~20 layouts/frame instead of 1,784.
2. Virtualise lists (`draw_catalog_list:8097`, `draw_doc_list:6941`, `draw_register_list:8329`): compute visible row range from viewport height/scroll, draw only those; keep a cached `Vec` of rows / precomputed cell strings, avoid re-running `catalog_rows()` and `filtered_rows()` every frame. Add a scroll offset/clip rect (egui `ScrollArea` or the existing manual pattern from the designer tree). For register lists cache `filtered_rows` keyed by filter/search/sort + data revision.
3. Stop per-frame V8 parsing in properties: cache the decoded `MetadataObject` (or the computed `Vec<PLine>`) keyed by node key + project revision. Best: give `PreservedObject`/`Project` a decoded cache (`HashMap<String, MetadataObject>` or `OnceLock` per object) invalidated only when `raw` changes, and have `model_props_lines` borrow it. Only clone field/module strings on click, not in every frame (`gui.rs:5103,5130`).
4. Make designer edits incremental: cache decoded source/preserved objects in `ConfigModel`; in `to_configuration` skip re-parsing unchanged objects and use `HashMap<(kind,name), &MetadataObject>` for `source_for`; after an edit patch only the affected object(s) in `session.db.config.objects` (and only regenerate forms/config for that object) instead of re-decoding all 2,702. In `try_commit_focus`, skip `refresh_project_view` when text == original or no model change occurred (`designer_edit` compare + `changed` flag from editor).
5. Keep the newly backgrounded load all the way through: move `initialize`'s heavy parts (work-project open/apply, `load_data_snapshot_file`, `save_data_snapshot`) to the loader thread or make them incremental/async; persist snapshot only when dirty and off the UI thread. First designer frame should run `ConfigModel::from_configuration` (or lazy per-object conversion) in the background/loading stage.

**P1 — make large forms and long sessions usable**
- `draw_generic_item`: cache precomputed display fields, table rows/cell strings, and layout buttons on `ItemForm`/App keyed by item `dirty`/revision; replace `render_layout(...).filter(Button).take(8)` (`:8868`) with a method that iterates only buttons (and stops after 8). Virtualise tabular rows and avoid cloning all `item.tables` every frame (`:8820-8824`).
- `designer_rows`: cache rows keyed by `designer_expanded` + config revision; or build rows incrementally only for expanded branches, and reuse `DRow` buffers. Use `Arc<str>`/indices instead of cloning keys/labels per row each frame.
- Loader: for `.dt`, reuse the inflated/parsed layout data between `process_config_entry` and `extract_layout_module` (parse each `.0` once), and avoid the second full dump pass by recording DataBase offsets during the metadata pass or streaming both in one pass; make `open_dt_config` avoid parsing table rows obviously, but also skip storing unused modules. For `1CD`, memory-map/read pages on demand instead of `std::fs::read` of 1.46 GB (`cd1.rs:450`), return row slices instead of copying the whole CONFIG table (`:544-556`), and cache the page list across `read_blob_data` calls (`:601-637`).
- `ListForm::open`/`refresh` (`forms/runtime.rs:957-1035`): build catalog list rows lazily from `db.catalog_items` (or cache compact row strings) instead of cloning every item's attrs into a `BTreeMap`; at minimum show a loading state / do it off the UI thread.
- Project open/save (`open_project_path`, `Project::open`, `save_to_str`): cache decoded `PreservedObject`s and avoid double decode at adopt; consider storing raw bytes/V8 binary instead of hex; move I/O+parse off the UI thread.

**P2 — trim residual per-frame/debug work**
- `handle_keys`: read `ctx.input` once per frame instead of cloning events in each branch; memoise `picker_matches` and `tab_search_matches` (keyed by buffer/table revision) so ArrowDown/typing does not rescan the whole catalog/table.
- `draw_props_view`: cache `label` lookup by key; avoid the double `Section` text draw if still present; avoid rebuilding `hit.fields` for off-screen lines (build hit rects only when a pointer is inside `props_rect`).
- Avoid per-frame `session.kind().to_string()`/`session.title()` clones and `format!` title/caption churn where trivial.
- `ConfigModel::to_configuration`: replace linear `source_for` with a `HashMap` if still needed after caching.

## Update after the object-editor and input work

- Fixed: `designer_rows` is now cached (`designer_rows_cached`, signature over search + expansion + model content) and only visible rows are painted.
- Fixed: `ListForm`/`RegisterListForm` filtering is cached behind `filtered_indices() -> Arc<Vec<usize>>` (the GUI no longer calls `filtered_rows()` per frame); the identity view (no search/filters/sort) is O(1).
- Fixed: properties-panel per-frame work is gone from the UI: the configurator now paints only the open object-editor window, whose «Основные» page reads a handful of fields; other pages build `TabContent` from the cached decoded metadata.
- Remaining P0/P1: accelerate `.dt`/1CD loading (double layout parse, full-file `std::fs::read`), move enterprise `initialize` (`apply_to_db` / snapshot load) off the UI thread, cache `TabContent` for very large objects, and avoid per-frame `enterprise_commands`/layout churn in enterprise lists.

## Loader optimization (meta::loader + storage::dt)

- `load_dt_plans` on the real 877 MiB accounting `.dt` went from **21.34 s to 8.44 s** (release, measured with `DT_TIMING=1`; quiet machine 8.44 s, contended 12.9–15.6 s).
- Changes: `.0` CONFIG resources are pre-screened with a short inflate prefix so only form layouts/modules are fully inflated (59,890 entries → ~2.6k layouts + ~1.3k modules instead of ~24k full binary decodes); form layouts/modules are decoded once instead of twice; independent metadata/`.0`/PARAMS work runs on up to 8 workers; V8 parser avoids unnecessary allocations; schema normalization works in place; `entry_from_row` moves single-chunk payloads; large cleanup runs in parallel.
- New ignored benchmark test: `meta::loader::tests::perf_load_dt_plans_cli` (`REMOVE1C_DT=<path> DT_TIMING=1 DT_TIMING_LOG=<file>`).

## Measurement plan

- Loader phases already log under `DT_TIMING=1` (`DT_TIMING_LOG=<temp path>`): `timing plans.read_sections/params/decode_config_files/form_layout_modules/build_configuration/derive_tables` (`meta/loader.rs`) and `timing read_database`, `timing pass2+pass3` (`core/dt_load.rs`). Run once in designer mode on the `.dt` and once with `1CD` (after adding similar timers around `Cd1File::open`, `load_configuration`, `derive_physical_mapping`, `load_with_mapping`).
- Add temporary `Instant` timers (behind an env flag) around: `initialize`, `ConfigModel::from_configuration`, `refresh_project_view`/`to_configuration`, `designer_rows`, `draw_props_view`, command-band layout, each list draw, and `draw_generic_item`; log duration + counts when >8 ms. Also log slow frames (>50 ms) from `App::ui` with the active mode/tab.
- Success criteria: input-to-paint within one vsync (<=16 ms) on the 2,702-object `.dt`; editor edit commit <100 ms (target <50 ms); startup-to-interactive dominated solely by loader phases, with the spinner responsive throughout; no single `to_configuration`/`to_metadata` call on the UI thread per frame/click.

## W27 memory/RSS baseline + storage settings (W27-1 / W27-5)

### Tooling

- `src/core/mem.rs`: process memory instrumentation without new crates.
  - Windows: `K32GetProcessMemoryInfo` (kernel32) -> working set / peak working set.
  - Non-Windows: `/proc/self/status` `VmRSS` / `VmHWM`, fallback `0`.
  - API: `current_rss_bytes()`, `peak_rss_bytes()`, `memory_counters()`, `mb_string()`, `mb_delta_string()`, `PhaseTimer::new(name)` (RAII; logs on drop or on `finish()`), `timing_enabled()`, `timing_log()`, `format_phase_line()`.
  - Timing log is enabled by `REMOVE1C_TIMING=1` or legacy `DT_TIMING=1`; lines go to stderr and, when `REMOVE1C_TIMING_LOG` / `DT_TIMING_LOG` is set, are appended to that file:
    `timing phase=<name> ms=<elapsed> rss_delta_mb=<+/-delta> rss_mb=<current> peak_mb=<peak>`.
- `src/bin/mem_info.rs` (`cargo build --release --bin mem_info`): loads a base read-only through the
  existing `api::Session` loaders (`open_base` / `open_base_config` / `open_dt` / `open_dt_config` / `open_cf`)
  and prints elapsed ms + RSS before/after/peak, loaded counts and effective memory/storage status.
  ```
  target\release\mem_info.exe <path-or-dir-with-1Cv8.1CD>              # full load (.dt/.1CD); config for .cf
  target\release\mem_info.exe --mode config <path>                    # configuration metadata only
  target\release\mem_info.exe --kind 1cd|dt|cf <path>                 # force source kind
  $env:REMOVE1C_TIMING='1'; target\release\mem_info.exe <path>        # also emits timing phase line
  ```
  Source files are only opened for reading; the tool never writes to the source infobase.
  Heavy bases (AccBase/UAT/ZUP/UPP) must be measured one at a time (`DT_WORKERS=2` on a 6 GB machine),
  not concurrently with other heavy loads or compiles.
- `src/core/storage.rs`: storage/memory settings (`StorageMode::{Auto,Memory,Hybrid,Disk}`,
  `StorageSettings`, env + optional INI file `%APPDATA%\remove-1c\storage.ini` or `REMOVE1C_CONFIG`;
  env vars `REMOVE1C_STORAGE_MODE`, `REMOVE1C_MEMORY_LIMIT_MB`, `REMOVE1C_MEMORY_HARD_LIMIT_MB`,
  `REMOVE1C_PAGE_CACHE_MB`, `REMOVE1C_RAW_CACHE_MB`, `REMOVE1C_CACHE_DIR`, `REMOVE1C_FORMS_CACHE`,
  `REMOVE1C_CACHE_COMPRESSION`). Defaults: `auto`, soft/hard limit `0` (unlimited/auto), page cache 64 MiB,
  raw cache 128 MiB, cache dir `%LOCALAPPDATA%\remove-1c\cache` (fallback temp), forms cache on,
  cache compression on. Global accessors: `storage_settings()`, `set_storage_settings()`,
  `update_storage_settings()`, `with_storage_settings()`, `cache_dir_for(base_path)` (`<cache_dir>/<FNV base hash>`),
  `effective_page_cache_bytes()`, `effective_raw_cache_bytes()`, `effective_storage_mode()`,
  `resolved_page_cache_bytes()`, `resolved_raw_cache_bytes()`, `resolved_cache_max_bytes()`,
  `cache_budget()`, `memory_status()`, `check_memory_limit()` (clear error when RSS >= hard limit).
  W27-17 adds `clamp_*_bytes()` / `resolved_*` derivation from the memory limit and `disk` mode.
  Startup hook: `startup::init_storage_settings()` (lazy global load also works without calling it).
  Invalid env/INI values: strict `from_env()` returns a clear error naming the variable/line; the global
  loader (`from_env_with_fallback()`) keeps the default for the offending field and warns on stderr.

### Known baseline numbers (before W27 data-layout optimizations)

| Base / scenario | Peak RSS | Time | Source |
|---|---|---|---|
| AccBase `1Cv8.1CD` full load (`auto`/memory, W26 state) | ~10 GB | ~441 s | W26-5 full load measurement (agent-b, read-only temp copy); target W27-7 is <= ~1.5-2 GB peak |
| UAT 2.2.31.1 `.cf` (metadata only, e.g. `open_cf`/`load_configuration_from_cf`) | ~1.16 GB | not pinned in W27-1 | W26 measurement (agent-a/b); confirm with `mem_info --mode config` |
| UAT 2.2.31.1 `.dt` full import | not pinned in W27-1 | ~37 s | W26 measurement; confirm with `mem_info` / `DT_TIMING=1` |
| ZUP 3.1.40.24 / UPP 1.3.290.1 `.dt`/`.cf` | to be filled by W27-2/W27-3 measurements | not measured by agent-c | run `mem_info` serially, not concurrently with other heavy loads |
| InfoBaseClone `1Cv8.1CD` full load (3.6 MB base, release, this host) | 17.3 MB peak (before 10.6 MB, +2.6 MB RSS) | 37.2 ms | `target\release\mem_info.exe C:\Users\victor\Documents\InfoBaseClone` |
| InfoBaseClone `1Cv8.1CD` config-only (release, this host) | 15.1 MB peak (before 9.6 MB, +1.7 MB RSS) | 11.9 ms | `target\release\mem_info.exe --mode config C:\Users\victor\Documents\InfoBaseClone` |
| InfoBaseClone full/config (debug build, this host) | 22.7 / 19.5 MB peak | 91.7 / 29.9 ms | same commands on `target\debug\mem_info.exe` |

### Measurement commands (serial, read-only originals)

```powershell
# build
$env:PATH = "C:\tmp\rea-tools\winlibs\app\mingw64\bin;" + $env:PATH
cargo build --release --bin mem_info

# release baseline + phase timings into a log file (example paths; read-only sources)
$env:REMOVE1C_TIMING = '1'
$env:REMOVE1C_TIMING_LOG = "$env:TEMP\remove1c-timing.log"
$env:DT_WORKERS = '2'
.\target\release\mem_info.exe --mode config "C:\Users\victor\Desktop\Projects\1c\configs\...\UATProf_2.2.31.1.cf"
.\target\release\mem_info.exe --mode full   "C:\Users\victor\Desktop\Projects\1c\configs\...\UATProf_2.2.31.1_new_unlock.dt"
.\target\release\mem_info.exe --mode full   "<path>\1Cv8.1CD"     # AccBase copy, never the pristine original

# storage settings smoke check (prints effective settings in mem_info output)
$env:REMOVE1C_STORAGE_MODE = 'hybrid'
$env:REMOVE1C_MEMORY_LIMIT_MB = '768'
$env:REMOVE1C_MEMORY_HARD_LIMIT_MB = '1024'
$env:REMOVE1C_PAGE_CACHE_MB = '64'
$env:REMOVE1C_RAW_CACHE_MB = '128'
.\target\release\mem_info.exe --mode config "C:\Users\victor\Documents\InfoBaseClone"
```

Note: peak RSS is the process-lifetime peak from the OS (`GetProcessMemoryInfo` / `VmHWM`); run each
measurement in a fresh `mem_info` process so previous loads do not inflate the peak.

## W27 consolidated results (memory / time)

Read-only measurements on this host, one heavy base at a time (never concurrently with other heavy
loads/compiles), each in a fresh process. `mem_info` reports process RSS/peak from the OS; `--mode
config` loads metadata only, `--mode full` loads data too. Real-base figures below are committed
measurements from the W27 tasks (AccBase/УАТ/ЗУП/УПП); synthetic rows are unit/benchmark numbers.

| Task | Scenario | Before | After | Notes |
|---|---|---|---|---|
| W27-1 | AccBase `1Cv8.1CD` full | ~10 GB / 441 s | baseline | W26-5 measurement; target for W27-7 |
| W27-1 | УАТ 2.2.31.1 `.cf` config | ~1.16 GB | baseline | metadata only |
| W27-1 | InfoBaseClone full (release) | 17.3 MB peak / 37.2 ms | baseline | 3.6 MB base; tooling sanity check |
| W27-2 | AccBase open (file-backed reader) | 1081 MB / 3.805 s | **25.5 MB / 0.121 s** | no whole-file read |
| W27-2 | AccBase config-only | 7763 MB / 588 s | **3975 MB / ~85–105 s** | 3114 objects; layout/MXL remain |
| W27-2 | AccBase full `load_from_cd1` | ~10 GB / 441 s | **5162 MB / 109.5 s** | 22 610 catalog elements, 65 docs, 32 219 info records, 12 postings |
| W27-2 | InfoBaseClone full (release) | 21.6 MB / 0.095 s | **12.9 MB / 0.025 s** | small-base regression check |
| W27-3 | Raw store УАТ | 34.0 MB | **22.2 MB** (−35%) | compact lazy `RawTableStore` |
| W27-3 | Raw store ЗУП | 977.6 MB | **185.1 MB** (−81%, 5.3×) | УПП after: 23.6 MB |
| W27-3 | Raw phase УАТ / ЗУП | 0.84 s / 16.55 s | **0.73 s / 12.55 s** | same row/cell/table counts |
| W27-6 | 8 server sessions (synthetic 20k catalog / 5k docs) | +51.1 MB / 55 ms | **+0.4 MB / 0 ms** | shared `Arc` config + COW `Db` |
| W27-6 | InfoBaseClone 4/8 sessions | — | ~+0.1 MB | per-session overhead |
| W27-9 | Snapshot save (72.5 MiB data snapshot) | 1371 ms / +97.7 MiB peak | **906 ms / +0.4 MiB peak** | streaming BufWriter + temp/rename |
| W27-9 | Snapshot load | 1814 ms | 1776 ms (peak −72.5 MiB) | staging copy retained for atomic rollback |
| W27-10 | GUI synthetic 30k list prep | 3.30 ms | **0.09 ms** (~36×) | cached visible rows/viewport |
| W27-10 | GUI synthetic search `filtered_indices_view` 30k | 7.63 s | **0.02 ms** | cached fingerprint/indices |
| W27-10 | GUI generic item 10k tabular clone | 183 ms | **1.43 ms** (~128×) | no full row/element clones per frame |
| W27-10 | GUI command band 1.5k commands | 3 layouts/panel compute | **3 layouts once, 0/frame** | `view_cache.rs` |
| W27-11 | УАТ `.cf` config-only peak/time | 1907 MB / 12.25 s | **1892 MB / 10.33 s** | layout parse/shrink/dedup |
| W27-11 | УАТ `.dt` config-only peak/time | 2023 MB / 17.61 s | **2000 MB / 11.38 s** | |
| W27-11 | ЗУП `.cf` config-only peak/time | 3821 MB / 87.58 s | **3797 MB / 72.04 s** | |
| W27-11 | УПП `.dt` config-only peak | 10244 MB | **9482 MB** | |
| W27-11 | Deduplicated live heap | duplicated modules | **59.7 MB (УАТ) / 146.9 MB (ЗУП) freed** | `deduplicate_module_storage` |
| W27-12 | Typed `Db` memory УАТ | 91.8 MB | **89.8 MB** | `shrink_to_fit`/`compact_typed_storage` |
| W27-12 | Typed `Db` memory ЗУП | 1776.6 MB | **1751.2 MB** | ~25 MB slack removed; `BTreeMap` rows still ~1.395 GB (69% empty slots, keys ~193 MB) |
| W27-13 | MXL template memory (AccBase) | ~1.37 GB templates; config 3993 MB / 140.5 s; full 5162 MB / 109.5 s | **~58 MiB templates; config 2697 MB / 14.9 s; full 3171 MB / 31.8 s** | lazy `MxlSource` (compressed raw bytes, decode on first use), `MxlCell` 88→56 B, `MxlFormat` 240→136 B, per-template string pool; УАТ `.cf` 1152.8 MB / 8.1 s |
| W27-14 | Compact typed row map (`BTreeMap` → sorted `RowMap` + interned `AttrKey`) | typed 1751.2 MB ЗУП / 89.8 MB УАТ / 329 MiB synthetic | **508.3 MiB (−71.0%) ЗУП / 24.6 MiB (−71.3%) УАТ / 158 MiB synthetic (125 after compact)** | ЗУП RSS 3056→2328 MB, peak 4478→3856 MB, 108.9→90.3 s; УАТ peak 2017→1535 MB, 17.6→10.7 s; keys 2933 interned / 128 KiB on ZUP; merged main `841fe4a` |
| W27-4 | Loader hooks: compact_storage, move/Arc layout, disk form-layout cache | AccBase config 2697 MB; full 3171 MB / 31.8 s; УАТ `.cf` 1153 MB; `.dt` 1280 MB; ЗУП 3797 MB; УПП 9482 MB | **AccBase config 1915 MB (warm 10.9 s, cold 38.7 s, no-cache 18.3 s); full 2547 MB / 27.5 s; УАТ `.cf` 1030 MB; `.dt` 1152 MB; ЗУП 1909 MB; УПП 2331 MB** | `parse_form_layout_text_cached` binary layout codec through `Cache`, move instead of clone, `compact_storage()` on all paths; +3 lib tests |
| W27-15 | Storage settings integration into cache layers | settings framework only (W27-5) | wired into `Cd1File` page cache / `RawTableStore` mode / `Cache` policy + `mem_info` status | no real-base load; tests stayed green |
| W27-16 | GUI storage/memory settings window | no UI control over settings | configurator + enterprise window (Ctrl+Shift+M): edit mode/limits/caches/cache_dir/flags, inline validation, atomic INI save via `save_ini_file`, live RSS/pressure/effective preview | +2 lib, +9 gui tests; legacy demo enterprise menu lacks the item (shortcut works) |
| W27-17 | Real memory-limit / disk-mode behavior + W27 summary | limits only reported; `mode=disk` did not change cache budgets; disk cache pruned only from puts in current process; `mem_info` printed diagnostics only | memory limits clamp runtime page/raw/disk-cache budgets; `mode=disk` caps in-memory caches 8/16 MiB; disk cache accounts for existing on-disk entries on first put and tightens under Soft/Hard pressure; 1CD page cache clears on pressure misses; `mem_info` prints budget + `--strict-memory` (exit 3); +5 lib tests (`1286` lib / `143` gui / `10` server) | no real-base speedup claimed; full Db/metadata disk offload still not implemented (documented below) |

### W27-15 wiring (what the numbers depend on)

- `Cd1File::open` / `Cd1File::from_bytes` default page-cache capacity:
  1. explicit `REMOVE1C_PAGE_CACHE_MB` env value (MiB, optional `m`/`mb` suffix; `0` → one page)
     if set and valid — clamped by `StorageSettings::clamp_page_cache_bytes` (disk-mode cap +
     memory-limit cap);
  2. otherwise `StorageSettings::resolved_page_cache_bytes()` (configured `page_cache_mb`
     clamped by `disk` mode cap 8 MiB and memory limit `L/32`, min 1 MiB; default 64 MiB);
  3. `open_with_cache_bytes` / `from_bytes_with_cache_bytes` always take an explicit budget and do
     not react to memory pressure.
  With configured memory limits the reader captures `(soft, hard)` at open; on a page-cache miss
  while RSS >= soft/hard the page cache is cleared and only the current page is inserted (max one
  page in RAM while pressure persists). `apply_memory_pressure()` does the same on demand.
- `RawTableStore`:
  - `REMOVE1C_RAW_MODE` (`full`/`eager` vs `compact`/`lazy`) remains the explicit override;
  - otherwise `RawStoreMode::from_settings(&storage_settings())` — `Compact` for every
    `StorageMode` (`auto`/`memory`/`hybrid`/`disk`), preserving the W27-3 compact default;
  - `raw_cache_mb` is reported through `memory_status`/`mem_info` (budget for decoded raw data) and
    does **not** switch the store to the eager `Full` layout; use `REMOVE1C_RAW_MODE=full` for that.
- `Cache::for_base` uses the process-global storage settings (`cache_dir_for(base_path)` =
  `<cache_dir>/<base_hash>`, `cache_compression`, `CachePolicy::from_settings` →
  `resolved_cache_max_bytes()`); `Cache::with_settings` / `Cache::for_base_with_settings` take
  explicit settings. Caches built from settings react to soft/hard memory pressure: soft limit
  prunes to 3/4 of the budget, hard limit to 1/2. On the first `put` of an instance the cache
  scans existing on-disk entries so an over-budget warm cache self-prunes instead of growing
  unchecked; overwrites update approximate byte/entry counters correctly.
- `mem_info` prints `storage:` (configured), `budget:` (resolved mode/budgets) before loading;
  after loading `memory:` (`MemoryStatus` with configured + budget values), `storage:`,
  `effective:` (resolved mode + runtime page/raw/disk-cache budgets, plus configured values),
  and `memory_check:` (`ok` / soft-limit warning / hard-limit exceeded). Hard limit is diagnostic
  by default; `--strict-memory` exits with code 3 when the hard limit is exceeded.

### W27-17 real limit / mode behavior (what actually enforces what)

Precedence documented in `src/core/storage.rs`: defaults < INI < env. `effective_*_bytes()`
return configured (pre-clamp) values for INI/GUI display and backwards compatibility; runtime
layers use `resolved_*_bytes()` / `cache_budget()` / `clamp_*_bytes()`.

| Setting | What it actually does now | Limitation / honest scope |
|---|---|---|
| `mode=auto` | Resolves to `hybrid` when a memory limit is set, else `memory` | Same behavior as resolved mode |
| `mode=memory` | No mode cap on page/raw caches; disk form-layout cache still controlled by `forms_cache`/`cache_max_mb` | Metadata and typed `Db` stay in RAM; old "no disk cache" wording was inaccurate |
| `mode=hybrid` | Same as memory; used automatically with limits; memory limits clamp cache budgets | No eviction/offload of metadata or `Db` to disk |
| `mode=disk` | Caps 1CD page cache at 8 MiB and raw cache at 16 MiB (smaller/0 kept); compact raw store; disk form-layout cache remains available when `forms_cache=true` | Does **not** offload metadata, modules, `RawTableStore` tables or `Db` rows to disk — full disk backing is not implemented. AccBase metadata still peaks ~1.7 GB in config-only mode |
| `memory_limit_mb` / `memory_hard_limit_mb` | Limit `L` = soft if >0 else hard. Page cache ≤ `max(1, L/32)` MiB, raw cache ≤ `max(1, L/16)` MiB, disk cache limit ≤ `max(1, L/4)` MiB (configured smaller values and page/raw `0` kept; disk `0` becomes `L/4`). Soft pressure prunes disk cache to 3/4 budget and clears 1CD page cache on misses; hard pressure prunes to 1/2 and bounds page cache to one page. `memory_limit_mb` also drives the server session limit (`REMOVE1C_SESSION_MEMORY_LIMIT_MB` overrides) | Does not kill/shrink the metadata/Db heap; `mem_info` reports soft/hard pressure and `--strict-memory` returns exit code 3 on hard-limit exceedance |
| `page_cache_mb` | 1CD LRU page cache capacity (clamped as above) | — |
| `raw_cache_mb` | Reported/resolved raw-cache budget, shown in `memory_status`/`mem_info` | Compact `RawTableStore` has no separate table cache and stays in RAM; budget is informational (no spill) |
| `cache_max_mb` | Per-base disk-cache byte limit (`CachePolicy::max_bytes`), clamped by `L/4` | Applies to form-layout cache entries (`forms` namespace) |
| `forms_cache` | Loader fast-path disk cache for decoded form layouts (read before inflate/parse; used by `.cf`/`.dt`/1CD paths) | Disabling forces direct parsing; other derived artifacts are not cached |
| `cache_compression` | Raw-DEFLATE payloads <64 MiB stored compressed only if smaller; header flag records it | Compressed entries above 64 MiB stored raw |
| `cache_dir` | Root for `<base_hash>/forms/*.r1c`; `REMOVE1C_CACHE_DIR` overrides | — |
| `REMOVE1C_SESSION_MEMORY_LIMIT_MB` | HTTP server per-session limit override; otherwise `memory_limit_mb` is used (0 = unlimited) | Only bounds session-attributed memory in `SessionManager` (W27-6) |

GUI note (W27-16 file is owned by the GUI task): the settings window shows configured
`effective_*` values in its preview/status rows; runtime clamps (disk-mode cap and memory-limit
derivation) are enforced by the layers and shown explicitly in `mem_info` (`budget:`/`effective:`)
and `MemoryStatus` budget fields. The GUI tests pin the configured values, so the window itself
was not edited in W27-17.

### W27-17 final measurements (release `mem_info`, this host, one base at a time)

Fresh process per run, source opened read-only, explicit temporary `REMOVE1C_CACHE_DIR`,
`DT_WORKERS=2`. "Warm" reuses the cache populated by the preceding cold run (form-layout cache).
Timings are approximate: the host was shared with another agent's build/measurement during parts
of the run; peaks for metadata-only loads came out slightly below the W27-4 committed figures.

| Base / scenario | Cold peak / time | Warm peak / time | Final RSS | Notes |
|---|---|---|---|---|
| AccBase `1Cv8.1CD` config-only | 1722.8 MB / 37.761 s | **1716.9 MB / 15.488 s** | 931.5 MB | 3114 objects; W27-4 reported 1915 MB / 10.9 s warm (host/worker variance) |
| AccBase `1Cv8.1CD` full | (cache already warm from config runs) **2549.1 MB / 39.693 s** | — | 1274.7 MB | 3114 objects, 22 609 catalog items, 65 docs, 32 219 info records; peak matches W27-4 ~2547 MB |
| УАТ 2.2.31.1 `.cf` config | 929.2 MB / 13.707 s | **920.3 MB / 4.813 s** | 391.1 MB | 2212 objects |
| УАТ 2.2.31.1 `.dt` config | 1052.5 MB / 12.560 s | **1042.4 MB / 5.863 s** | 448.2 MB | 2212 objects |
| ЗУП 3.1.40.24 `.cf` config | 1689.9 MB / 20.497 s | **1678.6 MB / 8.214 s** | 785.3 MB | 3378 objects |
| УПП 1.3.290.1 `.cf` config | 2293.0 MB / 22.380 s | **2292.0 MB / 14.611 s** | 1172.1 MB | 3939 objects |
| InfoBaseClone config, `mode=disk`, limit 512/1024 MiB | 11.9 MB / 17.0 ms | — | 11.4 MB | effective budgets: page 8 MB, raw 16 MB, disk 128 MB |
| InfoBaseClone config, `hard_limit=1 MiB`, `--strict-memory` | peak 11.8 MB | — | 11.5 MB | `memory_check: hard limit exceeded`, exit code 3 |

W27-7 status: AccBase full peak is ~2.55 GB (not yet ≤1.5–2 GB) and `disk` mode does not reduce
AccBase metadata peak because metadata/Db disk offload is not implemented; УАТ/ЗУП/УПП load
without OOM; tests are green (`1286` lib / `143` gui / `10` server).

### How to measure

```powershell
$env:PATH = "C:\tmp\rea-tools\winlibs\app\mingw64\bin;" + $env:PATH
cargo build --release --bin mem_info

# one base at a time, fresh process, read-only source
.\target\release\mem_info.exe --mode config "<path>\1Cv8.1CD"   # config-only
.\target\release\mem_info.exe --mode full   "<path>\1Cv8.1CD"   # full load
.\target\release\mem_info.exe --mode config "<path>\UATProf_2.2.31.1.cf"
.\target\release\mem_info.exe --mode full   "<path>\UATProf_2.2.31.1_new_unlock.dt"

# phase timings (stderr + optional log file)
$env:REMOVE1C_TIMING = '1'
$env:REMOVE1C_TIMING_LOG = "$env:TEMP\remove1c-timing.log"
.\target\release\mem_info.exe --mode full "<path>\1Cv8.1CD"

# storage settings smoke check (env overrides INI; INI defaults to %APPDATA%\remove-1c\storage.ini or REMOVE1C_CONFIG)
$env:REMOVE1C_STORAGE_MODE = 'hybrid'
$env:REMOVE1C_MEMORY_LIMIT_MB = '768'
$env:REMOVE1C_MEMORY_HARD_LIMIT_MB = '1024'
$env:REMOVE1C_PAGE_CACHE_MB = '64'
$env:REMOVE1C_RAW_CACHE_MB = '128'
$env:REMOVE1C_CACHE_MAX_MB = '512'
.\target\release\mem_info.exe --mode config "C:\Users\victor\Documents\InfoBaseClone"

# raw-store mode override for comparison
$env:REMOVE1C_RAW_MODE = 'full'   # or 'compact' (default)

# W27-17 limit/mode checks (use a temp cache dir so results are repeatable)
$env:REMOVE1C_CACHE_DIR = "$env:TEMP\remove1c-cache-check"
$env:REMOVE1C_STORAGE_MODE = 'disk'
$env:REMOVE1C_MEMORY_LIMIT_MB = '1024'
$env:REMOVE1C_MEMORY_HARD_LIMIT_MB = '2048'
.\target\release\mem_info.exe --mode config "C:\Users\victor\Documents\AccBase\1Cv8.1CD"
# expect budget: mode=disk page_cache_budget=8.0MB raw_cache_budget=16.0MB disk_cache_budget=256.0MB

$env:REMOVE1C_STORAGE_MODE = 'auto'
$env:REMOVE1C_MEMORY_LIMIT_MB = '512'
$env:REMOVE1C_MEMORY_HARD_LIMIT_MB = '0'
.\target\release\mem_info.exe --mode config "C:\Users\victor\Documents\InfoBaseClone"
# expect budget: page 16 MB, raw 32 MB, disk 128 MB

# hard limit failure is diagnostic by default; --strict-memory exits 3
$env:REMOVE1C_MEMORY_LIMIT_MB = '0'
$env:REMOVE1C_MEMORY_HARD_LIMIT_MB = '1'
.\target\release\mem_info.exe --mode config --strict-memory "C:\Users\victor\Documents\InfoBaseClone"
Write-Output "exit=$LASTEXITCODE"   # 3

Remove-Item Env:REMOVE1C_STORAGE_MODE, Env:REMOVE1C_MEMORY_LIMIT_MB, Env:REMOVE1C_MEMORY_HARD_LIMIT_MB -ErrorAction SilentlyContinue
Remove-Item -Recurse -Force $env:REMOVE1C_CACHE_DIR -ErrorAction SilentlyContinue
```

`mem_info` never writes to the source base. For repeatable storage/cache checks, point
`REMOVE1C_CACHE_DIR` at a temporary directory and delete it afterwards.
