//! Per-frame caches for the enterprise GUI.
//!
//! Large real configurations make every frame expensive if rows, command
//! links or form data are rebuilt on each repaint. These small helpers keep
//! the computed geometry/data and recompute only when their inputs change.
//! They are pure (no egui painter access except stored rects), so they are
//! covered by unit tests in `gui/tests.rs`.
use super::*;

/// Identifies a laid-out command band: command list revision/contents,
/// window position and band width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CommandBandKey {
    revision: u64,
    ptr: usize,
    len: usize,
    x_bits: u32,
    y_bits: u32,
    w_bits: u32,
}

/// Cached layout of the enterprise command band.
///
/// The band shows only the links that fit into `band_w`; measuring a link
/// shapes its text. With thousands of commands `enterprise_commands` only
/// exposes a handful at once, but even those were re-measured every frame.
/// The cache stores the visible links' rectangles and their indices into
/// `enterprise_commands`; a new frame draws them without measuring anything
/// as long as the command list and geometry stay unchanged.
#[derive(Default)]
pub(super) struct CommandBandCache {
    key: Option<CommandBandKey>,
    visible: Vec<(egui::Rect, usize)>,
}

impl CommandBandCache {
    /// Returns the visible command links `(rect, command_index)` laid out at
    /// `(x, band_y)` in a band `band_w` wide. `measure` is only called when
    /// the cache is invalidated, and only for commands that fit the band.
    pub(super) fn layout(
        &mut self,
        revision: u64,
        commands: &[EnterpriseCommand],
        x: f32,
        band_y: f32,
        band_w: f32,
        mut measure: impl FnMut(&str) -> f32,
    ) -> &[(egui::Rect, usize)] {
        let key = CommandBandKey {
            revision,
            ptr: commands.as_ptr() as usize,
            len: commands.len(),
            x_bits: x.to_bits(),
            y_bits: band_y.to_bits(),
            w_bits: band_w.to_bits(),
        };
        if self.key != Some(key) {
            let mut visible = Vec::new();
            let mut lx = 18.0f32;
            for (idx, cmd) in commands.iter().enumerate() {
                if lx >= band_w - 30.0 {
                    break;
                }
                let width = measure(&cmd.title);
                if lx + width > band_w - 12.0 && !visible.is_empty() {
                    break;
                }
                visible.push((
                    egui::Rect::from_min_size(
                        egui::pos2(x + lx, band_y + 16.0),
                        egui::vec2(width, 22.0),
                    ),
                    idx,
                ));
                lx += width + 24.0;
            }
            self.visible = visible;
            self.key = Some(key);
        }
        &self.visible
    }

    #[allow(dead_code)]
    pub(super) fn visible(&self) -> &[(egui::Rect, usize)] {
        &self.visible
    }
}

/// Command under a click among the visible links of [`CommandBandCache`].
#[allow(dead_code)]
pub(super) fn command_at_visible<'a>(
    commands: &'a [EnterpriseCommand],
    visible: &[(egui::Rect, usize)],
    pos: egui::Pos2,
) -> Option<&'a EnterpriseCommand> {
    visible
        .iter()
        .find(|(rect, _)| rect.contains(pos))
        .and_then(|(_, idx)| commands.get(*idx))
}

/// Cached column geometry of one list/register/choice table view.
#[derive(Clone, Debug)]
pub(super) struct ListTableLayout {
    pub columns: Vec<ListColumn>,
    pub widths: Vec<f32>,
    pub offsets: Vec<f32>,
    pub table_names: Vec<String>,
}

/// Builds the table layout (`visible_list_columns`, widths, offsets and list
/// table names) once for a list form model. Default list forms derive their
/// columns from elements on every `visible_list_columns()` call, so this
/// avoids repeated model traversal on each frame.
pub(super) fn build_list_table_layout(model: &FormModel, table_w: f32) -> ListTableLayout {
    let columns = list_column_specs(model);
    let widths = list_column_widths(&columns, table_w);
    let offsets: Vec<f32> = widths
        .iter()
        .scan(0.0f32, |acc, width| {
            let at = *acc;
            *acc += *width;
            Some(at)
        })
        .collect();
    let table_names = model.list_table_names();
    ListTableLayout {
        columns,
        widths,
        offsets,
        table_names,
    }
}

/// Cache key of a list table layout: list instance, model layout revision and
/// available table width.
pub(super) type ListLayoutKey = (u64, u64, u32);

/// Single-entry cache for the currently open list screen. Switching to
/// another list or changing columns/width rebuilds it.
#[derive(Default)]
pub(super) struct ListLayoutCache {
    key: Option<ListLayoutKey>,
    layout: Option<std::sync::Arc<ListTableLayout>>,
}

impl ListLayoutCache {
    pub(super) fn get_or_build(
        &mut self,
        key: ListLayoutKey,
        build: impl FnOnce() -> ListTableLayout,
    ) -> std::sync::Arc<ListTableLayout> {
        if self.key != Some(key) {
            self.layout = Some(std::sync::Arc::new(build()));
            self.key = Some(key);
        }
        self.layout
            .as_ref()
            .map(std::sync::Arc::clone)
            .expect("layout cache is populated on miss")
    }
}

/// Cheap fingerprint of the `marked` flags of list rows (used to cache the
/// catalog «только помеченные» filter without cloning the whole index list
/// every frame).
pub(super) fn marked_rows_fingerprint(rows: &[ListRow]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for row in rows {
        hash ^= row.marked as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash ^ (rows.len() as u64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MarkedKey {
    instance: u64,
    base_ptr: usize,
    marked_hash: u64,
}

/// Single-entry cache for the filtered indices of the catalog marked-only
/// view. The base `filtered_indices` vector is shared (`Arc`) and its pointer
/// plus the marked flags fingerprint form the cache key.
#[derive(Default)]
pub(super) struct MarkedFilterCache {
    key: Option<MarkedKey>,
    indices: Option<std::sync::Arc<Vec<usize>>>,
}

impl MarkedFilterCache {
    pub(super) fn get_or_build(
        &mut self,
        instance: u64,
        base: &std::sync::Arc<Vec<usize>>,
        marked_hash: u64,
        build: impl FnOnce() -> Vec<usize>,
    ) -> std::sync::Arc<Vec<usize>> {
        let key = MarkedKey {
            instance,
            base_ptr: std::sync::Arc::as_ptr(base) as usize,
            marked_hash,
        };
        if self.key != Some(key) {
            self.indices = Some(std::sync::Arc::new(build()));
            self.key = Some(key);
        }
        self.indices
            .as_ref()
            .map(std::sync::Arc::clone)
            .expect("marked filter cache is populated on miss")
    }
}

/// Generic single-entry cache keyed by a comparable key, returning a cheap
/// `Rc` clone so callers can use the value while mutating other `App` fields.
pub(super) struct KeyedCache<K, V> {
    key: Option<K>,
    value: Option<std::rc::Rc<V>>,
}

impl<K, V> Default for KeyedCache<K, V> {
    fn default() -> Self {
        Self {
            key: None,
            value: None,
        }
    }
}

impl<K: PartialEq, V> KeyedCache<K, V> {
    pub(super) fn get_or_build(&mut self, key: K, build: impl FnOnce() -> V) -> std::rc::Rc<V> {
        if self.key.as_ref() != Some(&key) || self.value.is_none() {
            self.value = Some(std::rc::Rc::new(build()));
            self.key = Some(key);
        }
        std::rc::Rc::clone(self.value.as_ref().expect("cache populated on miss"))
    }

    pub(super) fn invalidate(&mut self) {
        self.key = None;
        self.value = None;
    }

    #[allow(dead_code)]
    pub(super) fn cached(&self, key: &K) -> Option<std::rc::Rc<V>> {
        if self.key.as_ref() == Some(key) {
            self.value.as_ref().map(std::rc::Rc::clone)
        } else {
            None
        }
    }
}
