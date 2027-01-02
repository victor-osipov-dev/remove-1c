//! Editable in-memory configuration model with validation, conversion to and
//! from [`crate::meta::Configuration`], and a line-based text format.
//!
//! # Scope
//!
//! The model holds what the designer can currently edit: the configuration
//! name/synonym, the catalogs and documents with their attributes, tabular
//! sections, forms (and form elements) and object/form modules, the
//! accumulation and information registers with their dimensions and
//! resources, and document posting rules (movements from a tabular section to
//! an accumulation register). Other metadata object kinds (reports,
//! enumerations...) are not modeled yet; such objects can still be preserved
//! verbatim in `preserved_objects`.
//!
//! # Text format
//!
//! ```text
//! remove1c-config 1
//! name Учёт
//! synonym Учёт
//! catalog Номенклатура
//!   synonym Номенклатура
//!   code_length 9
//!   module &НаКлиенте\\nПроцедура Тест()\\nКонецПроцедуры
//!   attribute Наименование
//!     synonym Наименование
//!     type string
//!     required false
//!   form ФормаСписка
//!     synonym Форма списка
//!     kind list
//!     module &НаСервере\\n...
//!     form_attribute Объект
//!       title Объект
//!       type_hint СправочникСсылка.Номенклатура
//!       main true
//!     form_command Записать
//!       title Записать
//!       action ЗаписатьОбработка
//!     element Список
//!       kind table
//!       data_path Список
//!       title Список
//! document Заказы
//!   synonym Заказы
//!   posting true
//!   number_length 9
//!   number_auto true
//!   number_periodicity none
//!   tabular Товары
//!     synonym Товары
//!     attribute Номенклатура
//!       synonym Номенклатура
//!       type ref Номенклатура
//!       required false
//! accumulation_register ОстаткиТоваров
//!   synonym Остатки товаров
//!   kind balances
//!   dimension Номенклатура
//!     synonym Номенклатура
//!     type ref Номенклатура
//!     required false
//!   resource Количество
//!     synonym Количество
//!     type number 15 0
//!     required false
//! information_register КурсыВалют
//!   synonym Курсы валют
//!   periodic true
//! posting_rule Заказы Товары ОстаткиТоваров
//!   dim_map Номенклатура Номенклатура
//!   resource_map Количество Количество
//! ```
//!
//! Posting rule lines take three space-separated identifiers (document,
//! tabular section, accumulation register); each mapping line takes the
//! register attribute and the document tabular column.
//!
//! Indentation is cosmetic. The first content line is the header; every other
//! line is `<keyword> <value>`. Names, synonyms, modules, titles and data paths
//! keep the rest of the line verbatim (so spaces are fine) and use `\\`, `\n`
//! and `\r` escapes. Blank lines and `#` comments are ignored. Order of
//! objects, attributes, tabular sections, forms, form attributes, form
//! commands and form elements is preserved. Form attributes (`form_attribute`
//! with `title`, `type_hint`, `main`) and form commands (`form_command` with
//! `title`, `action`) are model/project data: `meta::Configuration` has no
//! round-trip fields for them, so CONFIG write-back only transfers form name,
//! synonym, kind and module.
//! Files saved before forms and modules existed still load: those sections are
//! simply absent and default to empty. The same holds for the numbering lines
//! (`code_length`, `number_length`, `number_auto`, `number_periodicity`): an
//! old file without them loads with a length of 0 (platform default),
//! automatic numbering off and non-periodic numbering.
//!
//! # Numbering
//!
//! `number_length`/`code_length` are digit/character counts, `0` meaning the
//! platform default. `number_periodicity` uses the 1C numerator periodicity
//! values: `none` (`Непериодический`), `year` (`Год`), `quarter` (`Квартал`),
//! `month` (`Месяц`) and `day` (`День`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::Path;

use crate::meta::rights::{self, Right};
use crate::meta::{self, ObjectKind};

/// Small attribute type used by the editable model.
///
/// `Number { precision, scale }` follows the usual SQL meaning: `precision` is
/// the total number of digits and `scale` the number of fractional digits
/// (matching `meta::TypeDef::Number { length, precision }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeDef {
    String,
    Number { precision: u32, scale: u32 },
    Date,
    Bool,
    Ref { to: String },
    Any,
}

/// Attribute of a catalog, document or tabular section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttrDef {
    pub name: String,
    pub synonym: String,
    pub ty: TypeDef,
    pub required: bool,
}

impl AttrDef {
    pub fn new(name: impl Into<String>, synonym: impl Into<String>, ty: TypeDef) -> Self {
        AttrDef {
            name: name.into(),
            synonym: synonym.into(),
            ty,
            required: false,
        }
    }
}

/// Tabular section of a catalog or document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabularDef {
    pub name: String,
    pub synonym: String,
    pub attributes: Vec<AttrDef>,
}

impl TabularDef {
    pub fn new(name: impl Into<String>, synonym: impl Into<String>) -> Self {
        TabularDef {
            name: name.into(),
            synonym: synonym.into(),
            attributes: Vec::new(),
        }
    }
}

/// Kind of a form in the editable model.
///
/// [`FormKind::Other`] keeps a kind the designer does not know yet, so a form
/// imported from a future metadata source is not silently reclassified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormKind {
    Item,
    List,
    Choice,
    Other(String),
}

/// Element (control) of a form.
///
/// `kind` is a free-form string (`table`, `field`, `group`, ...) because the
/// real layout metadata grows new control kinds. `data_path` and `title` are
/// optional: the 1CD layout parser does not always find them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormElementDef {
    pub name: String,
    pub kind: String,
    pub data_path: Option<String>,
    pub title: Option<String>,
}

impl FormElementDef {
    pub fn new(name: impl Into<String>, kind: impl Into<String>) -> Self {
        FormElementDef {
            name: name.into(),
            kind: kind.into(),
            data_path: None,
            title: None,
        }
    }
}

/// Attribute (form item) declared on a form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormAttrDef {
    pub name: String,
    pub title: String,
    /// Optional type hint as text (for example `Строка` or `Число(15,2)`).
    pub ty_hint: Option<String>,
    /// Marks the main form attribute (1C "Основной реквизит").
    pub main: bool,
}

impl FormAttrDef {
    pub fn new(name: impl Into<String>, title: impl Into<String>) -> Self {
        FormAttrDef {
            name: name.into(),
            title: title.into(),
            ty_hint: None,
            main: false,
        }
    }
}

/// Command declared on a form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormCommandDef {
    pub name: String,
    pub title: String,
    /// Optional handler procedure name.
    pub action: Option<String>,
}

impl FormCommandDef {
    pub fn new(name: impl Into<String>, title: impl Into<String>) -> Self {
        FormCommandDef {
            name: name.into(),
            title: title.into(),
            action: None,
        }
    }
}

/// Form of a catalog or document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormDef {
    pub name: String,
    pub synonym: String,
    pub kind: FormKind,
    /// Source text of the form module (empty if none).
    pub module: String,
    /// Form attributes (items) declared by the form.
    pub attributes: Vec<FormAttrDef>,
    /// Form commands declared by the form.
    pub commands: Vec<FormCommandDef>,
    pub elements: Vec<FormElementDef>,
}

impl FormDef {
    pub fn new(name: impl Into<String>, synonym: impl Into<String>, kind: FormKind) -> Self {
        FormDef {
            name: name.into(),
            synonym: synonym.into(),
            kind,
            module: String::new(),
            attributes: Vec::new(),
            commands: Vec::new(),
            elements: Vec::new(),
        }
    }
}

/// Catalog definition in the editable model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogDef {
    pub name: String,
    pub synonym: String,
    /// Source text of the object module (empty if none).
    pub module: String,
    pub attributes: Vec<AttrDef>,
    pub tabular_sections: Vec<TabularDef>,
    pub forms: Vec<FormDef>,
    /// Code length in characters; `0` means the platform default.
    ///
    /// `meta::MetadataObject` has a single `number_length` field shared by all
    /// object kinds, so for a catalog it carries the code length and is
    /// imported/exported through this field.
    pub code_length: usize,
}

/// Periodicity of document numbering.
///
/// Mirrors 1C's numerator periodicity; the designer text format uses the
/// tokens in parentheses:
///
/// | 1C value          | text       |
/// |-------------------|------------|
/// | `Непериодический` | `none`     |
/// | `Год`             | `year`     |
/// | `Квартал`         | `quarter`  |
/// | `Месяц`           | `month`    |
/// | `День`            | `day`      |
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NumberPeriodicity {
    /// No period in the number (1C `Непериодический`).
    #[default]
    NonPeriodic,
    /// Number restarts every year (1C `Год`).
    Year,
    /// Number restarts every quarter (1C `Квартал`).
    Quarter,
    /// Number restarts every month (1C `Месяц`).
    Month,
    /// Number restarts every day (1C `День`).
    Day,
}

/// Document definition in the editable model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentDef {
    pub name: String,
    pub synonym: String,
    /// Source text of the object module (empty if none).
    pub module: String,
    pub attributes: Vec<AttrDef>,
    pub tabular_sections: Vec<TabularDef>,
    pub forms: Vec<FormDef>,
    /// Posting is allowed for this document.
    pub posting: bool,
    /// Number length in digits; `0` means the platform default.
    pub number_length: usize,
    /// Numbers are assigned automatically on write.
    pub number_auto: bool,
    /// Periodicity of the numbering.
    pub number_periodicity: NumberPeriodicity,
}

/// Largest accepted code/number length (`0` means the platform default).
///
/// This is a sanity bound for the editing API and the text parser, not a 1C
/// limit: the real infobase may store a wider number field.
pub const MAX_NUMBER_LENGTH: usize = 32;

/// Kind of an accumulation register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccKind {
    /// Remains ("balances"): keeps the current balance of the resources.
    Balances,
    /// Turnovers: keeps only movements for a period.
    Turnovers,
}

/// Accumulation register definition in the editable model.
///
/// `dimensions` identify a record and `resources` hold the accumulated values.
/// The register's forms, module and tabular sections are not modeled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccumulationRegisterDef {
    pub name: String,
    pub synonym: String,
    pub kind: AccKind,
    pub dimensions: Vec<AttrDef>,
    pub resources: Vec<AttrDef>,
}

impl AccumulationRegisterDef {
    pub fn new(name: impl Into<String>, synonym: impl Into<String>, kind: AccKind) -> Self {
        AccumulationRegisterDef {
            name: name.into(),
            synonym: synonym.into(),
            kind,
            dimensions: Vec::new(),
            resources: Vec::new(),
        }
    }
}

/// Information register definition in the editable model.
///
/// A periodic register exposes the standard `Период` field; `periodic` keeps
/// that flag. Forms, module and tabular sections are not modeled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InformationRegisterDef {
    pub name: String,
    pub synonym: String,
    pub periodic: bool,
    pub dimensions: Vec<AttrDef>,
    pub resources: Vec<AttrDef>,
}

impl InformationRegisterDef {
    pub fn new(name: impl Into<String>, synonym: impl Into<String>, periodic: bool) -> Self {
        InformationRegisterDef {
            name: name.into(),
            synonym: synonym.into(),
            periodic,
            dimensions: Vec::new(),
            resources: Vec::new(),
        }
    }
}

/// Posting rule (document movements): every row of a document tabular section
/// writes one movement to an accumulation register or one accounting entry to
/// an accounting register.
///
/// Each map pair is `(register attribute, document tabular column)`. It is the
/// editable-model counterpart of [`crate::core::PostingRule`]; `meta` has no
/// place for movements, so rules are applied to [`crate::core::Db`] directly
/// by `apply_config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostingRuleDef {
    pub document: String,
    pub tabular_section: String,
    pub register: String,
    /// `(register dimension, document tabular column)` pairs.
    pub dim_map: Vec<(String, String)>,
    /// `(register resource, document tabular column)` pairs.
    pub resource_map: Vec<(String, String)>,
}

impl PostingRuleDef {
    pub fn new(
        document: impl Into<String>,
        tabular_section: impl Into<String>,
        register: impl Into<String>,
    ) -> Self {
        PostingRuleDef {
            document: document.into(),
            tabular_section: tabular_section.into(),
            register: register.into(),
            dim_map: Vec::new(),
            resource_map: Vec::new(),
        }
    }

    /// Add `(register dimension, document column)` to the mapping.
    pub fn with_dim(
        mut self,
        register_attribute: impl Into<String>,
        document_attribute: impl Into<String>,
    ) -> Self {
        self.dim_map
            .push((register_attribute.into(), document_attribute.into()));
        self
    }

    /// Add `(register resource, document column)` to the mapping.
    pub fn with_resource(
        mut self,
        register_attribute: impl Into<String>,
        document_attribute: impl Into<String>,
    ) -> Self {
        self.resource_map
            .push((register_attribute.into(), document_attribute.into()));
        self
    }

    fn key(&self) -> String {
        format!(
            "{}.{}.{}",
            self.document, self.tabular_section, self.register
        )
    }
}

/// Metadata object of a kind not represented by the editable collections
/// above (enumerations, constants, reports, document journals, business
/// processes, tasks, ...), preserved verbatim through model round-trips.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreservedObject {
    pub kind: ObjectKind,
    pub name: String,
    pub synonym: String,
    /// Canonical V8 text of the full `meta::MetadataObject`.
    pub raw: String,
}

/// Decoded metadata cache for [`PreservedObject::raw`] snapshots.
///
/// `PreservedObject` stores the canonical V8 text of the full metadata object.
/// Decoding it (forms, layouts, modules) is expensive, and the same snapshot
/// is read repeatedly: property panel frames, `to_configuration` after every
/// designer edit, etc. The cache is keyed by the hash of `raw` and verifies the
/// decoded object's name and kind, so a collision simply re-decodes.
fn decoded_cache() -> &'static std::sync::Mutex<std::collections::HashMap<u64, std::sync::Arc<meta::MetadataObject>>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<u64, std::sync::Arc<meta::MetadataObject>>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn raw_key(raw: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    raw.hash(&mut h);
    h.finish()
}

fn decode_preserved_arc(raw: &str) -> Option<std::sync::Arc<meta::MetadataObject>> {
    let key = raw_key(raw);
    if let Ok(cache) = decoded_cache().lock() {
        if let Some(meta) = cache.get(&key) {
            return Some(meta.clone());
        }
    }
    let value = meta::v8text::parse(raw).ok()?;
    let object = std::sync::Arc::new(meta::extension::object_from_v8(&value).ok()?);
    if let Ok(mut cache) = decoded_cache().lock() {
        if cache.len() > 8192 {
            cache.clear();
        }
        cache.insert(key, object.clone());
    }
    Some(object)
}

fn remember_preserved(raw: &str, object: &meta::MetadataObject) {
    if let Ok(mut cache) = decoded_cache().lock() {
        if cache.len() > 8192 {
            cache.clear();
        }
        cache.insert(raw_key(raw), std::sync::Arc::new(object.clone()));
    }
}

impl PreservedObject {
    /// Builds a verbatim snapshot of any metadata object.
    pub fn from_metadata(object: &meta::MetadataObject) -> Option<Self> {
        let value = meta::extension::object_to_v8(object);
        let raw = meta::v8text::write(&value);
        // `object_to_v8`/`object_from_v8` keep the metadata fields but not
        // every decoded form layout attribute, so remember the full decoded
        // object for this raw snapshot. In-process round-trips
        // (`from_configuration` -> `to_configuration`/apply) then keep form
        // layouts, events and form modules intact.
        remember_preserved(&raw, object);
        Some(PreservedObject {
            kind: object.kind.clone(),
            name: object.name.clone(),
            synonym: object.synonym.clone(),
            raw,
        })
    }

    /// Decodes the full metadata object stored in this snapshot.
    pub fn to_metadata(&self) -> Option<meta::MetadataObject> {
        self.to_metadata_arc().map(|m| (*m).clone())
    }

    /// Decoded metadata object shared through the cache (cheap to clone: one
    /// `Arc` refcount bump instead of reparsing the V8 text).
    pub fn to_metadata_arc(&self) -> Option<std::sync::Arc<meta::MetadataObject>> {
        decode_preserved_arc(&self.raw)
    }
}

impl PreservedObject {
    fn from_meta(object: &meta::MetadataObject) -> Option<Self> {
        Self::from_metadata(object)
    }

    fn to_meta(&self) -> Option<meta::MetadataObject> {
        self.to_metadata()
    }

    fn from_raw_line(hex_text: &str, line: usize) -> Result<Self, String> {
        let bytes = decode_hex(hex_text)
            .map_err(|e| line_error(line, format!("preserved object: {}", e)))?;
        let raw = String::from_utf8(bytes)
            .map_err(|e| line_error(line, format!("preserved object utf8: {}", e)))?;
        let value = meta::v8text::parse(&raw)
            .map_err(|e| line_error(line, format!("preserved object V8: {}", e)))?;
        let object = meta::extension::object_from_v8(&value)
            .map_err(|e| line_error(line, format!("preserved object: {}", e)))?;
        remember_preserved(&raw, &object);
        Ok(PreservedObject {
            kind: object.kind,
            name: object.name,
            synonym: object.synonym,
            raw,
        })
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{:02x}", byte);
    }
    out
}

fn decode_hex(text: &str) -> Result<Vec<u8>, String> {
    if text.len() % 2 != 0 {
        return Err("odd hex length".into());
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let nibble = |b: u8| -> Result<u8, String> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(format!("invalid hex digit '{}'", b as char)),
        }
    };
    for pair in bytes.chunks_exact(2) {
        out.push((nibble(pair[0])? << 4) | nibble(pair[1])?);
    }
    Ok(out)
}

/// Role definition in the editable model: object rights and global rights.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleDef {
    pub name: String,
    /// Metadata object name -> granted rights (sorted, no duplicates).
    pub objects: BTreeMap<String, Vec<Right>>,
    /// Global rights not tied to an object (sorted, no duplicates).
    pub global: Vec<Right>,
    /// Metadata object name -> row-level restriction expressions (RLS).
    pub restrictions: BTreeMap<String, Vec<String>>,
}

impl RoleDef {
    pub fn new(name: impl Into<String>) -> Self {
        RoleDef {
            name: name.into(),
            objects: BTreeMap::new(),
            global: Vec::new(),
            restrictions: BTreeMap::new(),
        }
    }

    /// Adds/replaces the RLS restriction expressions of this role on `object`.
    /// Every expression is validated first; an invalid expression leaves the
    /// existing restrictions unchanged.
    pub fn set_restriction<I, S>(
        &mut self,
        object: &str,
        expressions: I,
    ) -> Result<(), ModelError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let object = object.trim();
        if object.is_empty() {
            return Err(ModelError::EmptyName);
        }
        let mut validated = Vec::new();
        for expression in expressions {
            let expression = expression.as_ref().trim();
            rights::CompiledRestriction::parse(expression).map_err(|_| {
                ModelError::InvalidValue {
                    field: "restriction",
                    value: expression.to_string(),
                }
            })?;
            if !validated.iter().any(|e: &String| e == expression) {
                validated.push(expression.to_string());
            }
        }
        let key = self
            .restrictions
            .keys()
            .find(|k| k.eq_ignore_ascii_case(object))
            .cloned()
            .unwrap_or_else(|| object.to_string());
        if validated.is_empty() {
            self.restrictions.remove(&key);
        } else {
            self.restrictions.insert(key, validated);
        }
        Ok(())
    }

    pub fn remove_restriction(&mut self, object: &str) -> bool {
        let wanted = object.trim().to_lowercase();
        let key = self
            .restrictions
            .keys()
            .find(|k| k.trim().to_lowercase() == wanted)
            .cloned();
        match key {
            Some(key) => self.restrictions.remove(&key).is_some(),
            None => false,
        }
    }

    pub fn row_restrictions(&self, object: &str) -> Vec<String> {
        let wanted = object.trim().to_lowercase();
        self.restrictions
            .iter()
            .find(|(k, _)| k.trim().to_lowercase() == wanted)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }

    pub fn grant_object(&mut self, object: impl Into<String>, right: Right) {
        let object = object.into();
        let want = object.to_lowercase();
        let key = self
            .objects
            .keys()
            .find(|k| k.to_lowercase() == want)
            .cloned()
            .unwrap_or(object);
        let rights = self.objects.entry(key).or_default();
        if !rights.contains(&right) {
            rights.push(right);
            rights.sort();
        }
    }

    pub fn revoke_object(&mut self, object: &str, right: Right) -> bool {
        let want = object.to_lowercase();
        let Some(key) = self
            .objects
            .keys()
            .find(|k| k.to_lowercase() == want)
            .cloned()
        else {
            return false;
        };
        let removed = match self.objects.get_mut(&key) {
            Some(rights) => {
                let before = rights.len();
                rights.retain(|r| *r != right);
                rights.len() != before
            }
            None => false,
        };
        if self.objects.get(&key).map(|r| r.is_empty()).unwrap_or(false) {
            self.objects.remove(&key);
        }
        removed
    }

    pub fn grant_global(&mut self, right: Right) {
        if !self.global.contains(&right) {
            self.global.push(right);
            self.global.sort();
        }
    }

    pub fn revoke_global(&mut self, right: Right) -> bool {
        let before = self.global.len();
        self.global.retain(|r| *r != right);
        self.global.len() != before
    }

    /// `true` when this role alone allows `right` on `object` (global rights
    /// and [`Right::Administration`] are taken into account).
    pub fn has_object_right(&self, object: &str, right: Right) -> bool {
        if self.global.contains(&Right::Administration) || self.global.contains(&right) {
            return true;
        }
        let want = object.to_lowercase();
        self.objects
            .iter()
            .find(|(k, _)| k.to_lowercase() == want)
            .map(|(_, rights)| rights.contains(&right))
            .unwrap_or(false)
    }

    /// Convert to the runtime [`rights::Role`]. Administrator role names
    /// always receive global [`Right::Administration`].
    pub fn to_rights_role(&self) -> rights::Role {
        let mut role = rights::Role::new(self.name.clone());
        for (object, granted) in &self.objects {
            for right in granted {
                role.grant_object(object.clone(), *right);
            }
        }
        for right in &self.global {
            role.grant(*right);
        }
        if rights::is_admin_role_name(&self.name) {
            role.grant(Right::Administration);
        }
        for (object, expressions) in &self.restrictions {
            for expression in expressions {
                if role.add_restriction(object, expression).is_err() {
                    // Invalid expressions cannot be stored through the model
                    // API; ignore any hand-crafted invalid value defensively.
                    continue;
                }
            }
        }
        role
    }

    /// Convert from the runtime [`rights::Role`].
    pub fn from_rights_role(role: &rights::Role) -> RoleDef {
        let mut def = RoleDef::new(role.name.clone());
        for (object, granted) in &role.objects {
            let mut list: Vec<Right> = granted.iter().copied().collect();
            list.sort();
            list.dedup();
            if !list.is_empty() {
                def.objects.insert(object.clone(), list);
            }
        }
        let mut global: Vec<Right> = role.global.iter().copied().collect();
        global.sort();
        global.dedup();
        def.global = global;
        for (object, expressions) in &role.restrictions {
            if !expressions.is_empty() {
                def.restrictions
                    .insert(object.clone(), expressions.clone());
            }
        }
        def
    }
}

/// Infobase user definition in the editable model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserDef {
    pub name: String,
    pub full_name: String,
    pub roles: Vec<String>,
    pub disabled: bool,
    /// PBKDF2-HMAC-SHA256 password hash (lowercase hex; empty = no password).
    pub password_hash: String,
    /// Per-user password salt (lowercase hex; empty = no password).
    pub password_salt: String,
    /// PBKDF2 iteration count (0 = no password).
    pub password_iterations: u32,
}

impl UserDef {
    pub fn new(name: impl Into<String>) -> Self {
        UserDef {
            name: name.into(),
            full_name: String::new(),
            roles: Vec::new(),
            disabled: false,
            password_hash: String::new(),
            password_salt: String::new(),
            password_iterations: 0,
        }
    }

    pub fn with_full_name(mut self, full_name: impl Into<String>) -> Self {
        self.full_name = full_name.into();
        self
    }

    pub fn with_role(mut self, role: impl Into<String>) -> Self {
        self.roles.push(role.into());
        self
    }

    pub fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }

    /// Sets (hashes) the password; an empty password removes it.
    pub fn with_password(mut self, password: &str) -> Self {
        self.set_password(password);
        self
    }

    pub fn set_password(&mut self, password: &str) {
        let user = rights::User::new(self.name.clone()).with_password(password);
        self.password_hash = user.password_hash;
        self.password_salt = user.password_salt;
        self.password_iterations = user.password_iterations;
    }

    pub fn clear_password(&mut self) {
        self.password_hash.clear();
        self.password_salt.clear();
        self.password_iterations = 0;
    }

    pub fn has_password(&self) -> bool {
        !self.password_hash.is_empty()
    }

    pub fn check_password(&self, password: &str) -> bool {
        rights::verify_password(
            password,
            &self.password_hash,
            &self.password_salt,
            self.password_iterations,
        )
    }

    pub fn to_rights_user(&self) -> rights::User {
        rights::User {
            name: self.name.clone(),
            full_name: self.full_name.clone(),
            roles: self.roles.clone(),
            disabled: self.disabled,
            password_hash: self.password_hash.clone(),
            password_salt: self.password_salt.clone(),
            password_iterations: self.password_iterations,
        }
    }
}

/// Editable configuration: name, synonym and the object collections.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigModel {
    pub name: String,
    pub synonym: String,
    pub catalogs: Vec<CatalogDef>,
    pub documents: Vec<DocumentDef>,
    pub accumulation_registers: Vec<AccumulationRegisterDef>,
    pub information_registers: Vec<InformationRegisterDef>,
    /// Document posting rules (movements from tabular sections to accumulation
    /// or accounting registers), applied to the runtime database on
    /// `apply_config`.
    pub posting_rules: Vec<PostingRuleDef>,
    /// Roles with object and global rights.
    pub roles: Vec<RoleDef>,
    /// Infobase users assigned to roles.
    pub users: Vec<UserDef>,
    /// Objects of other kinds kept verbatim so loading/modifying an accounting
    /// configuration does not drop enumerations, constants, reports, etc.
    pub preserved_objects: Vec<PreservedObject>,
    /// Original metadata snapshots of the modeled objects (catalogs,
    /// documents, registers) used to keep form layouts/modules and other
    /// non-modeled fields across import/export.
    pub source_objects: Vec<PreservedObject>,
    /// Common modules (общие модули) with their BSL sources and context flags.
    pub common_modules: Vec<meta::CommonModule>,
}

/// Which object an attribute-editing call addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectRef {
    Catalog(String),
    Document(String),
}

impl ObjectRef {
    pub fn catalog(name: impl Into<String>) -> Self {
        ObjectRef::Catalog(name.into())
    }
    pub fn document(name: impl Into<String>) -> Self {
        ObjectRef::Document(name.into())
    }
}

/// Which register a dimension/resource-editing call addresses.
///
/// Registers are separate from [`ObjectRef`] because they have their own
/// collections and no forms, modules or tabular sections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterRef {
    Accumulation(String),
    Information(String),
}

impl RegisterRef {
    pub fn accumulation(name: impl Into<String>) -> Self {
        RegisterRef::Accumulation(name.into())
    }
    pub fn information(name: impl Into<String>) -> Self {
        RegisterRef::Information(name.into())
    }
}

/// Errors of the editing API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelError {
    EmptyName,
    DuplicateName { kind: &'static str, name: String },
    NotFound { kind: &'static str, name: String },
    InvalidValue { field: &'static str, value: String },
}

impl ModelError {
    fn duplicate(kind: &'static str, name: &str) -> Self {
        ModelError::DuplicateName {
            kind,
            name: name.to_string(),
        }
    }
    fn not_found(kind: &'static str, name: &str) -> Self {
        ModelError::NotFound {
            kind,
            name: name.to_string(),
        }
    }
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelError::EmptyName => write!(f, "name must not be empty"),
            ModelError::DuplicateName { kind, name } => {
                write!(f, "duplicate {} name '{}'", kind, name)
            }
            ModelError::NotFound { kind, name } => write!(f, "{} '{}' not found", kind, name),
            ModelError::InvalidValue { field, value } => {
                write!(f, "invalid {} '{}'", field, value)
            }
        }
    }
}

impl std::error::Error for ModelError {}

// ---------------------------------------------------------------------------
// Editing API
// ---------------------------------------------------------------------------

/// Common attribute/tabular/form access shared by catalogs and documents.
trait ObjectDef {
    fn synonym_mut(&mut self) -> &mut String;
    fn module_mut(&mut self) -> &mut String;
    fn attributes_mut(&mut self) -> &mut Vec<AttrDef>;
    fn tabular_sections_mut(&mut self) -> &mut Vec<TabularDef>;
    fn forms_mut(&mut self) -> &mut Vec<FormDef>;
}

impl ObjectDef for CatalogDef {
    fn synonym_mut(&mut self) -> &mut String {
        &mut self.synonym
    }
    fn module_mut(&mut self) -> &mut String {
        &mut self.module
    }
    fn attributes_mut(&mut self) -> &mut Vec<AttrDef> {
        &mut self.attributes
    }
    fn tabular_sections_mut(&mut self) -> &mut Vec<TabularDef> {
        &mut self.tabular_sections
    }
    fn forms_mut(&mut self) -> &mut Vec<FormDef> {
        &mut self.forms
    }
}

impl ObjectDef for DocumentDef {
    fn synonym_mut(&mut self) -> &mut String {
        &mut self.synonym
    }
    fn module_mut(&mut self) -> &mut String {
        &mut self.module
    }
    fn attributes_mut(&mut self) -> &mut Vec<AttrDef> {
        &mut self.attributes
    }
    fn tabular_sections_mut(&mut self) -> &mut Vec<TabularDef> {
        &mut self.tabular_sections
    }
    fn forms_mut(&mut self) -> &mut Vec<FormDef> {
        &mut self.forms
    }
}

/// Dimension/resource access shared by the two register kinds.
trait RegisterFields {
    fn fields_mut(&mut self) -> (&mut Vec<AttrDef>, &mut Vec<AttrDef>);
}

impl RegisterFields for AccumulationRegisterDef {
    fn fields_mut(&mut self) -> (&mut Vec<AttrDef>, &mut Vec<AttrDef>) {
        (&mut self.dimensions, &mut self.resources)
    }
}

impl RegisterFields for InformationRegisterDef {
    fn fields_mut(&mut self) -> (&mut Vec<AttrDef>, &mut Vec<AttrDef>) {
        (&mut self.dimensions, &mut self.resources)
    }
}

fn register_field_kind(resource: bool) -> &'static str {
    if resource {
        "resource"
    } else {
        "dimension"
    }
}

fn check_name(name: &str) -> Result<(), ModelError> {
    if name.trim().is_empty() {
        Err(ModelError::EmptyName)
    } else {
        Ok(())
    }
}

fn check_number_length(field: &'static str, length: usize) -> Result<(), ModelError> {
    if length > MAX_NUMBER_LENGTH {
        Err(ModelError::InvalidValue {
            field,
            value: length.to_string(),
        })
    } else {
        Ok(())
    }
}

fn ensure_unique<'a>(
    names: impl Iterator<Item = &'a str>,
    name: &str,
    kind: &'static str,
) -> Result<(), ModelError> {
    if names.into_iter().any(|existing| existing == name) {
        Err(ModelError::duplicate(kind, name))
    } else {
        Ok(())
    }
}

fn find_attr_mut<'a>(attrs: &'a mut [AttrDef], name: &str) -> Result<&'a mut AttrDef, ModelError> {
    attrs
        .iter_mut()
        .find(|a| a.name == name)
        .ok_or_else(|| ModelError::not_found("attribute", name))
}

fn find_field_mut<'a>(
    fields: &'a mut [AttrDef],
    name: &str,
    kind: &'static str,
) -> Result<&'a mut AttrDef, ModelError> {
    fields
        .iter_mut()
        .find(|a| a.name == name)
        .ok_or_else(|| ModelError::not_found(kind, name))
}

fn find_tabular_mut<'a>(
    sections: &'a mut [TabularDef],
    name: &str,
) -> Result<&'a mut TabularDef, ModelError> {
    sections
        .iter_mut()
        .find(|s| s.name == name)
        .ok_or_else(|| ModelError::not_found("tabular section", name))
}

fn find_form_mut<'a>(
    forms: &'a mut [FormDef],
    name: &str,
) -> Result<&'a mut FormDef, ModelError> {
    forms
        .iter_mut()
        .find(|f| f.name == name)
        .ok_or_else(|| ModelError::not_found("form", name))
}

fn find_element_mut<'a>(
    elements: &'a mut [FormElementDef],
    name: &str,
) -> Result<&'a mut FormElementDef, ModelError> {
    elements
        .iter_mut()
        .find(|e| e.name == name)
        .ok_or_else(|| ModelError::not_found("form element", name))
}

impl ConfigModel {
    pub fn new(name: impl Into<String>, synonym: impl Into<String>) -> Self {
        ConfigModel {
            name: name.into(),
            synonym: synonym.into(),
            ..ConfigModel::default()
        }
    }

    pub fn catalog(&self, name: &str) -> Option<&CatalogDef> {
        self.catalogs.iter().find(|c| c.name == name)
    }

    pub fn document(&self, name: &str) -> Option<&DocumentDef> {
        self.documents.iter().find(|d| d.name == name)
    }

    pub fn accumulation_register(&self, name: &str) -> Option<&AccumulationRegisterDef> {
        self.accumulation_registers.iter().find(|r| r.name == name)
    }

    pub fn information_register(&self, name: &str) -> Option<&InformationRegisterDef> {
        self.information_registers.iter().find(|r| r.name == name)
    }

    /// Dimensions and resources of a register that may be targeted by a
    /// posting rule.
    ///
    /// Accumulation registers come from the editable collections; accounting
    /// registers are kept as preserved metadata snapshots (the editable model
    /// does not rewrite their standard fields and attributes). Explicit
    /// Dimension/Resource roles win; otherwise non-numeric attributes are
    /// dimensions and numeric ones are resources.
    pub fn posting_register_fields(&self, name: &str) -> Option<(Vec<String>, Vec<String>)> {
        if let Some(register) = self.accumulation_register(name) {
            return Some((
                register
                    .dimensions
                    .iter()
                    .map(|a| a.name.clone())
                    .collect(),
                register.resources.iter().map(|a| a.name.clone()).collect(),
            ));
        }
        let object = self
            .preserved_objects
            .iter()
            .find(|p| p.name == name && p.kind == meta::ObjectKind::AccountingRegister)?
            .to_metadata_arc()?;
        if object.kind != meta::ObjectKind::AccountingRegister {
            return None;
        }
        let explicit = object.attributes.iter().any(|a| {
            matches!(
                a.role,
                meta::AttributeRole::Dimension | meta::AttributeRole::Resource
            )
        });
        let mut dimensions = Vec::new();
        let mut resources = Vec::new();
        for attribute in &object.attributes {
            let is_resource = if explicit {
                attribute.role == meta::AttributeRole::Resource
            } else {
                matches!(attribute.ty, meta::TypeDef::Number { .. })
            };
            if is_resource {
                resources.push(attribute.name.clone());
            } else {
                dimensions.push(attribute.name.clone());
            }
        }
        Some((dimensions, resources))
    }

    fn register_mut(
        &mut self,
        register: &RegisterRef,
    ) -> Result<&mut dyn RegisterFields, ModelError> {
        match register {
            RegisterRef::Accumulation(name) => self
                .accumulation_registers
                .iter_mut()
                .find(|r| &r.name == name)
                .map(|r| r as &mut dyn RegisterFields)
                .ok_or_else(|| ModelError::not_found("accumulation register", name)),
            RegisterRef::Information(name) => self
                .information_registers
                .iter_mut()
                .find(|r| &r.name == name)
                .map(|r| r as &mut dyn RegisterFields)
                .ok_or_else(|| ModelError::not_found("information register", name)),
        }
    }

    fn object_mut(&mut self, object: &ObjectRef) -> Result<&mut dyn ObjectDef, ModelError> {
        match object {
            ObjectRef::Catalog(name) => self
                .catalogs
                .iter_mut()
                .find(|c| &c.name == name)
                .map(|c| c as &mut dyn ObjectDef)
                .ok_or_else(|| ModelError::not_found("catalog", name)),
            ObjectRef::Document(name) => self
                .documents
                .iter_mut()
                .find(|d| &d.name == name)
                .map(|d| d as &mut dyn ObjectDef)
                .ok_or_else(|| ModelError::not_found("document", name)),
        }
    }

    // -- objects ------------------------------------------------------------

    pub fn add_catalog(
        &mut self,
        name: impl Into<String>,
        synonym: impl Into<String>,
    ) -> Result<(), ModelError> {
        let name = name.into();
        check_name(&name)?;
        ensure_unique(self.catalogs.iter().map(|c| c.name.as_str()), &name, "catalog")?;
        self.catalogs.push(CatalogDef {
            name,
            synonym: synonym.into(),
            module: String::new(),
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            code_length: 0,
        });
        Ok(())
    }

    pub fn remove_catalog(&mut self, name: &str) -> Result<(), ModelError> {
        let pos = self
            .catalogs
            .iter()
            .position(|c| c.name == name)
            .ok_or_else(|| ModelError::not_found("catalog", name))?;
        self.catalogs.remove(pos);
        Ok(())
    }

    /// Rename a catalog and update every `Ref` attribute pointing to it.
    ///
    /// Ref targets are updated rather than rejected: a configuration with a
    /// dangling reference is not useful, and the new name is checked to be
    /// unique within the catalog collection.
    pub fn rename_catalog(&mut self, old: &str, new: &str) -> Result<(), ModelError> {
        check_name(new)?;
        let pos = self
            .catalogs
            .iter()
            .position(|c| c.name == old)
            .ok_or_else(|| ModelError::not_found("catalog", old))?;
        if old != new {
            ensure_unique(self.catalogs.iter().map(|c| c.name.as_str()), new, "catalog")?;
        }
        self.catalogs[pos].name = new.to_string();
        self.rename_refs(old, new);
        Ok(())
    }

    pub fn add_document(
        &mut self,
        name: impl Into<String>,
        synonym: impl Into<String>,
    ) -> Result<(), ModelError> {
        let name = name.into();
        check_name(&name)?;
        ensure_unique(
            self.documents.iter().map(|d| d.name.as_str()),
            &name,
            "document",
        )?;
        self.documents.push(DocumentDef {
            name,
            synonym: synonym.into(),
            module: String::new(),
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            number_periodicity: NumberPeriodicity::NonPeriodic,
        });
        Ok(())
    }

    pub fn remove_document(&mut self, name: &str) -> Result<(), ModelError> {
        let pos = self
            .documents
            .iter()
            .position(|d| d.name == name)
            .ok_or_else(|| ModelError::not_found("document", name))?;
        self.documents.remove(pos);
        Ok(())
    }

    /// Rename a document and update every `Ref` attribute pointing to it.
    pub fn rename_document(&mut self, old: &str, new: &str) -> Result<(), ModelError> {
        check_name(new)?;
        let pos = self
            .documents
            .iter()
            .position(|d| d.name == old)
            .ok_or_else(|| ModelError::not_found("document", old))?;
        if old != new {
            ensure_unique(
                self.documents.iter().map(|d| d.name.as_str()),
                new,
                "document",
            )?;
        }
        self.documents[pos].name = new.to_string();
        self.rename_refs(old, new);
        Ok(())
    }

    pub fn set_document_posting(&mut self, name: &str, posting: bool) -> Result<(), ModelError> {
        let doc = self
            .documents
            .iter_mut()
            .find(|d| d.name == name)
            .ok_or_else(|| ModelError::not_found("document", name))?;
        doc.posting = posting;
        Ok(())
    }

    /// Set the number length of a document (`0` = platform default).
    pub fn set_document_number_length(
        &mut self,
        name: &str,
        length: usize,
    ) -> Result<(), ModelError> {
        check_number_length("number length", length)?;
        let doc = self
            .documents
            .iter_mut()
            .find(|d| d.name == name)
            .ok_or_else(|| ModelError::not_found("document", name))?;
        doc.number_length = length;
        Ok(())
    }

    /// Set whether a document is numbered automatically on write.
    pub fn set_document_number_auto(
        &mut self,
        name: &str,
        auto: bool,
    ) -> Result<(), ModelError> {
        let doc = self
            .documents
            .iter_mut()
            .find(|d| d.name == name)
            .ok_or_else(|| ModelError::not_found("document", name))?;
        doc.number_auto = auto;
        Ok(())
    }

    /// Set the numbering periodicity of a document.
    pub fn set_document_number_periodicity(
        &mut self,
        name: &str,
        periodicity: NumberPeriodicity,
    ) -> Result<(), ModelError> {
        let doc = self
            .documents
            .iter_mut()
            .find(|d| d.name == name)
            .ok_or_else(|| ModelError::not_found("document", name))?;
        doc.number_periodicity = periodicity;
        Ok(())
    }

    /// Set the code length of a catalog (`0` = platform default).
    pub fn set_catalog_code_length(
        &mut self,
        name: &str,
        length: usize,
    ) -> Result<(), ModelError> {
        check_number_length("code length", length)?;
        let catalog = self
            .catalogs
            .iter_mut()
            .find(|c| c.name == name)
            .ok_or_else(|| ModelError::not_found("catalog", name))?;
        catalog.code_length = length;
        Ok(())
    }

    /// Rewrite `Ref { to: old }` to `new` in all attributes of all objects and
    /// tabular sections.
    fn rename_refs(&mut self, old: &str, new: &str) {
        fn rewrite(attrs: &mut [AttrDef], old: &str, new: &str) {
            for attr in attrs {
                if let TypeDef::Ref { to } = &mut attr.ty {
                    if to == old {
                        *to = new.to_string();
                    }
                }
            }
        }
        for catalog in &mut self.catalogs {
            rewrite(&mut catalog.attributes, old, new);
            for section in &mut catalog.tabular_sections {
                rewrite(&mut section.attributes, old, new);
            }
        }
        for document in &mut self.documents {
            rewrite(&mut document.attributes, old, new);
            for section in &mut document.tabular_sections {
                rewrite(&mut section.attributes, old, new);
            }
        }
        for register in &mut self.accumulation_registers {
            rewrite(&mut register.dimensions, old, new);
            rewrite(&mut register.resources, old, new);
        }
        for register in &mut self.information_registers {
            rewrite(&mut register.dimensions, old, new);
            rewrite(&mut register.resources, old, new);
        }
    }

    // -- registers ----------------------------------------------------------

    pub fn add_accumulation_register(
        &mut self,
        name: impl Into<String>,
        synonym: impl Into<String>,
        kind: AccKind,
    ) -> Result<(), ModelError> {
        let name = name.into();
        check_name(&name)?;
        ensure_unique(
            self.accumulation_registers.iter().map(|r| r.name.as_str()),
            &name,
            "accumulation register",
        )?;
        self.accumulation_registers
            .push(AccumulationRegisterDef::new(name, synonym, kind));
        Ok(())
    }

    pub fn remove_accumulation_register(&mut self, name: &str) -> Result<(), ModelError> {
        let pos = self
            .accumulation_registers
            .iter()
            .position(|r| r.name == name)
            .ok_or_else(|| ModelError::not_found("accumulation register", name))?;
        self.accumulation_registers.remove(pos);
        Ok(())
    }

    /// Rename an accumulation register and update every `Ref` pointing to it.
    pub fn rename_accumulation_register(
        &mut self,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        let pos = self
            .accumulation_registers
            .iter()
            .position(|r| r.name == old)
            .ok_or_else(|| ModelError::not_found("accumulation register", old))?;
        if old != new {
            ensure_unique(
                self.accumulation_registers.iter().map(|r| r.name.as_str()),
                new,
                "accumulation register",
            )?;
        }
        self.accumulation_registers[pos].name = new.to_string();
        self.rename_refs(old, new);
        Ok(())
    }

    pub fn set_accumulation_register_kind(
        &mut self,
        name: &str,
        kind: AccKind,
    ) -> Result<(), ModelError> {
        let register = self
            .accumulation_registers
            .iter_mut()
            .find(|r| r.name == name)
            .ok_or_else(|| ModelError::not_found("accumulation register", name))?;
        register.kind = kind;
        Ok(())
    }

    pub fn add_information_register(
        &mut self,
        name: impl Into<String>,
        synonym: impl Into<String>,
        periodic: bool,
    ) -> Result<(), ModelError> {
        let name = name.into();
        check_name(&name)?;
        ensure_unique(
            self.information_registers.iter().map(|r| r.name.as_str()),
            &name,
            "information register",
        )?;
        self.information_registers
            .push(InformationRegisterDef::new(name, synonym, periodic));
        Ok(())
    }

    pub fn remove_information_register(&mut self, name: &str) -> Result<(), ModelError> {
        let pos = self
            .information_registers
            .iter()
            .position(|r| r.name == name)
            .ok_or_else(|| ModelError::not_found("information register", name))?;
        self.information_registers.remove(pos);
        Ok(())
    }

    /// Rename an information register and update every `Ref` pointing to it.
    pub fn rename_information_register(&mut self, old: &str, new: &str) -> Result<(), ModelError> {
        check_name(new)?;
        let pos = self
            .information_registers
            .iter()
            .position(|r| r.name == old)
            .ok_or_else(|| ModelError::not_found("information register", old))?;
        if old != new {
            ensure_unique(
                self.information_registers.iter().map(|r| r.name.as_str()),
                new,
                "information register",
            )?;
        }
        self.information_registers[pos].name = new.to_string();
        self.rename_refs(old, new);
        Ok(())
    }

    pub fn set_information_register_periodic(
        &mut self,
        name: &str,
        periodic: bool,
    ) -> Result<(), ModelError> {
        let register = self
            .information_registers
            .iter_mut()
            .find(|r| r.name == name)
            .ok_or_else(|| ModelError::not_found("information register", name))?;
        register.periodic = periodic;
        Ok(())
    }

    // Dimensions and resources share the register's field namespace, so a name
    // must be unique across both collections (as 1C requires for record fields).

    pub fn add_register_dimension(
        &mut self,
        register: &RegisterRef,
        dimension: AttrDef,
    ) -> Result<(), ModelError> {
        self.add_register_field(register, dimension, false)
    }

    pub fn add_register_resource(
        &mut self,
        register: &RegisterRef,
        resource: AttrDef,
    ) -> Result<(), ModelError> {
        self.add_register_field(register, resource, true)
    }

    pub fn remove_register_dimension(
        &mut self,
        register: &RegisterRef,
        name: &str,
    ) -> Result<(), ModelError> {
        self.remove_register_field(register, name, false)
    }

    pub fn remove_register_resource(
        &mut self,
        register: &RegisterRef,
        name: &str,
    ) -> Result<(), ModelError> {
        self.remove_register_field(register, name, true)
    }

    pub fn rename_register_dimension(
        &mut self,
        register: &RegisterRef,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        self.rename_register_field(register, old, new, false)
    }

    pub fn rename_register_resource(
        &mut self,
        register: &RegisterRef,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        self.rename_register_field(register, old, new, true)
    }

    pub fn set_register_dimension_type(
        &mut self,
        register: &RegisterRef,
        name: &str,
        ty: TypeDef,
    ) -> Result<(), ModelError> {
        self.set_register_field_type(register, name, ty, false)
    }

    pub fn set_register_resource_type(
        &mut self,
        register: &RegisterRef,
        name: &str,
        ty: TypeDef,
    ) -> Result<(), ModelError> {
        self.set_register_field_type(register, name, ty, true)
    }

    fn add_register_field(
        &mut self,
        register: &RegisterRef,
        field: AttrDef,
        resource: bool,
    ) -> Result<(), ModelError> {
        check_name(&field.name)?;
        let kind = register_field_kind(resource);
        let reg = self.register_mut(register)?;
        let (dimensions, resources) = reg.fields_mut();
        ensure_unique(
            dimensions
                .iter()
                .chain(resources.iter())
                .map(|a| a.name.as_str()),
            &field.name,
            kind,
        )?;
        if resource {
            resources.push(field);
        } else {
            dimensions.push(field);
        }
        Ok(())
    }

    fn remove_register_field(
        &mut self,
        register: &RegisterRef,
        name: &str,
        resource: bool,
    ) -> Result<(), ModelError> {
        let kind = register_field_kind(resource);
        let reg = self.register_mut(register)?;
        let (dimensions, resources) = reg.fields_mut();
        let fields = if resource { resources } else { dimensions };
        let pos = fields
            .iter()
            .position(|a| a.name == name)
            .ok_or_else(|| ModelError::not_found(kind, name))?;
        fields.remove(pos);
        Ok(())
    }

    fn rename_register_field(
        &mut self,
        register: &RegisterRef,
        old: &str,
        new: &str,
        resource: bool,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        let kind = register_field_kind(resource);
        let reg = self.register_mut(register)?;
        let (dimensions, resources) = reg.fields_mut();
        if old != new {
            ensure_unique(
                dimensions
                    .iter()
                    .chain(resources.iter())
                    .map(|a| a.name.as_str()),
                new,
                kind,
            )?;
        }
        let fields = if resource { resources } else { dimensions };
        find_field_mut(fields, old, kind)?.name = new.to_string();
        Ok(())
    }

    fn set_register_field_type(
        &mut self,
        register: &RegisterRef,
        name: &str,
        ty: TypeDef,
        resource: bool,
    ) -> Result<(), ModelError> {
        let kind = register_field_kind(resource);
        let reg = self.register_mut(register)?;
        let (dimensions, resources) = reg.fields_mut();
        let fields = if resource { resources } else { dimensions };
        find_field_mut(fields, name, kind)?.ty = ty;
        Ok(())
    }

    // -- posting rules ------------------------------------------------------

    /// Add a document posting rule after checking that the document, its
    /// tabular section, the target register and all mapped fields exist.
    pub fn add_posting_rule(&mut self, rule: PostingRuleDef) -> Result<(), ModelError> {
        check_name(&rule.document)?;
        check_name(&rule.tabular_section)?;
        check_name(&rule.register)?;
        let key = rule.key();
        ensure_unique(
            self.posting_rules.iter().map(|r| r.key()).collect::<Vec<_>>().iter().map(|s| s.as_str()),
            &key,
            "posting rule",
        )?;
        let document = self
            .documents
            .iter()
            .find(|d| d.name == rule.document)
            .ok_or_else(|| ModelError::not_found("document", &rule.document))?;
        let section = document
            .tabular_sections
            .iter()
            .find(|s| s.name == rule.tabular_section)
            .ok_or_else(|| ModelError::not_found("tabular section", &rule.tabular_section))?;
        let (register_dimensions, register_resources) = self
            .posting_register_fields(&rule.register)
            .ok_or_else(|| ModelError::not_found("register", &rule.register))?;
        for (register_attr, document_attr) in &rule.dim_map {
            if !register_dimensions.iter().any(|a| a == register_attr) {
                return Err(ModelError::not_found("register dimension", register_attr));
            }
            if !section.attributes.iter().any(|a| &a.name == document_attr) {
                return Err(ModelError::not_found("attribute", document_attr));
            }
        }
        for (register_attr, document_attr) in &rule.resource_map {
            if !register_resources.iter().any(|a| a == register_attr) {
                return Err(ModelError::not_found("register resource", register_attr));
            }
            if !section.attributes.iter().any(|a| &a.name == document_attr) {
                return Err(ModelError::not_found("attribute", document_attr));
            }
        }
        self.posting_rules.push(rule);
        Ok(())
    }

    /// Remove the posting rule for `document` / `tabular_section` / `register`.
    pub fn remove_posting_rule(
        &mut self,
        document: &str,
        tabular_section: &str,
        register: &str,
    ) -> Result<(), ModelError> {
        let pos = self
            .posting_rules
            .iter()
            .position(|r| {
                r.document == document
                    && r.tabular_section == tabular_section
                    && r.register == register
            })
            .ok_or_else(|| {
                ModelError::not_found(
                    "posting rule",
                    &format!("{}.{}.{}", document, tabular_section, register),
                )
            })?;
        self.posting_rules.remove(pos);
        Ok(())
    }

    // -- roles and users ----------------------------------------------------

    fn role_index(&self, name: &str) -> Option<usize> {
        let want = name.to_lowercase();
        self.roles
            .iter()
            .position(|r| r.name.to_lowercase() == want)
    }

    fn user_index(&self, name: &str) -> Option<usize> {
        let want = name.to_lowercase();
        self.users
            .iter()
            .position(|u| u.name.to_lowercase() == want)
    }

    pub fn role(&self, name: &str) -> Option<&RoleDef> {
        self.role_index(name).map(|i| &self.roles[i])
    }

    pub fn role_mut(&mut self, name: &str) -> Option<&mut RoleDef> {
        let index = self.role_index(name)?;
        self.roles.get_mut(index)
    }

    pub fn add_role(&mut self, name: impl Into<String>) -> Result<(), ModelError> {
        let name = name.into();
        check_name(&name)?;
        if self.role(&name).is_some() {
            return Err(ModelError::duplicate("role", &name));
        }
        let mut role = RoleDef::new(name);
        if rights::is_admin_role_name(&role.name) {
            role.grant_global(Right::Administration);
        }
        self.roles.push(role);
        Ok(())
    }

    pub fn remove_role(&mut self, name: &str) -> Result<(), ModelError> {
        let index = self
            .role_index(name)
            .ok_or_else(|| ModelError::not_found("role", name))?;
        let canonical = self.roles[index].name.clone();
        let assigned = self
            .users
            .iter()
            .any(|u| u.roles.iter().any(|r| r.to_lowercase() == canonical.to_lowercase()));
        if assigned {
            return Err(ModelError::InvalidValue {
                field: "role",
                value: canonical,
            });
        }
        self.roles.remove(index);
        Ok(())
    }

    pub fn grant_role_right(
        &mut self,
        role: &str,
        object: impl Into<String>,
        right: Right,
    ) -> Result<(), ModelError> {
        let target = self
            .role_mut(role)
            .ok_or_else(|| ModelError::not_found("role", role))?;
        target.grant_object(object, right);
        Ok(())
    }

    pub fn revoke_role_right(
        &mut self,
        role: &str,
        object: &str,
        right: Right,
    ) -> Result<bool, ModelError> {
        let target = self
            .role_mut(role)
            .ok_or_else(|| ModelError::not_found("role", role))?;
        Ok(target.revoke_object(object, right))
    }

    pub fn grant_role_global(&mut self, role: &str, right: Right) -> Result<(), ModelError> {
        let target = self
            .role_mut(role)
            .ok_or_else(|| ModelError::not_found("role", role))?;
        target.grant_global(right);
        Ok(())
    }

    pub fn revoke_role_global(&mut self, role: &str, right: Right) -> Result<bool, ModelError> {
        let target = self
            .role_mut(role)
            .ok_or_else(|| ModelError::not_found("role", role))?;
        Ok(target.revoke_global(right))
    }

    /// Sets the RLS restriction of `role` on `object` (empty expression
    /// removes it). The expression is validated with the safe RLS predicate
    /// parser; invalid syntax returns [`ModelError::InvalidValue`].
    pub fn set_role_restriction(
        &mut self,
        role: &str,
        object: &str,
        expression: &str,
    ) -> Result<(), ModelError> {
        let target = self
            .role_mut(role)
            .ok_or_else(|| ModelError::not_found("role", role))?;
        let expression = expression.trim();
        if expression.is_empty() {
            target.remove_restriction(object);
            Ok(())
        } else {
            target.set_restriction(object, [expression])
        }
    }

    /// Removes the RLS restriction of `role` on `object`; `true` if one existed.
    pub fn clear_role_restriction(&mut self, role: &str, object: &str) -> Result<bool, ModelError> {
        let target = self
            .role_mut(role)
            .ok_or_else(|| ModelError::not_found("role", role))?;
        Ok(target.remove_restriction(object))
    }

    pub fn user(&self, name: &str) -> Option<&UserDef> {
        self.user_index(name).map(|i| &self.users[i])
    }

    pub fn user_mut(&mut self, name: &str) -> Option<&mut UserDef> {
        let index = self.user_index(name)?;
        self.users.get_mut(index)
    }

    pub fn add_user(&mut self, user: UserDef) -> Result<(), ModelError> {
        let mut user = user;
        check_name(&user.name)?;
        if self.user(&user.name).is_some() {
            return Err(ModelError::duplicate("user", &user.name));
        }
        let mut canonical_roles: Vec<String> = Vec::new();
        for role_name in &user.roles {
            let wanted = role_name.to_lowercase();
            let actual = self
                .roles
                .iter()
                .find(|r| r.name.to_lowercase() == wanted)
                .map(|r| r.name.clone())
                .ok_or_else(|| ModelError::not_found("role", role_name))?;
            if !canonical_roles
                .iter()
                .any(|existing| existing.to_lowercase() == actual.to_lowercase())
            {
                canonical_roles.push(actual);
            }
        }
        user.roles = canonical_roles;
        self.users.push(user);
        Ok(())
    }

    pub fn add_user_with_roles<I, S>(
        &mut self,
        name: impl Into<String>,
        full_name: impl Into<String>,
        roles: I,
    ) -> Result<(), ModelError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut user = UserDef::new(name).with_full_name(full_name);
        for role in roles {
            user = user.with_role(role);
        }
        self.add_user(user)
    }

    pub fn remove_user(&mut self, name: &str) -> Result<(), ModelError> {
        let index = self
            .user_index(name)
            .ok_or_else(|| ModelError::not_found("user", name))?;
        self.users.remove(index);
        Ok(())
    }

    pub fn assign_role(&mut self, user: &str, role: &str) -> Result<(), ModelError> {
        let canonical = self
            .role(role)
            .map(|r| r.name.clone())
            .ok_or_else(|| ModelError::not_found("role", role))?;
        let target = self
            .user_mut(user)
            .ok_or_else(|| ModelError::not_found("user", user))?;
        if !target
            .roles
            .iter()
            .any(|existing| existing.to_lowercase() == canonical.to_lowercase())
        {
            target.roles.push(canonical);
        }
        Ok(())
    }

    pub fn revoke_role(&mut self, user: &str, role: &str) -> Result<bool, ModelError> {
        let target = self
            .user_mut(user)
            .ok_or_else(|| ModelError::not_found("user", user))?;
        let want = role.to_lowercase();
        let before = target.roles.len();
        target.roles.retain(|existing| existing.to_lowercase() != want);
        Ok(target.roles.len() != before)
    }

    pub fn set_user_disabled(&mut self, user: &str, disabled: bool) -> Result<(), ModelError> {
        let target = self
            .user_mut(user)
            .ok_or_else(|| ModelError::not_found("user", user))?;
        target.disabled = disabled;
        Ok(())
    }

    /// Sets (hashes) or clears (empty password) the password of a user.
    pub fn set_user_password(&mut self, user: &str, password: &str) -> Result<(), ModelError> {
        let target = self
            .user_mut(user)
            .ok_or_else(|| ModelError::not_found("user", user))?;
        target.set_password(password);
        Ok(())
    }

    // -- attributes ---------------------------------------------------------

    pub fn add_attribute(
        &mut self,
        object: &ObjectRef,
        attribute: AttrDef,
    ) -> Result<(), ModelError> {
        check_name(&attribute.name)?;
        let attrs = self.object_mut(object)?.attributes_mut();
        ensure_unique(
            attrs.iter().map(|a| a.name.as_str()),
            &attribute.name,
            "attribute",
        )?;
        attrs.push(attribute);
        Ok(())
    }

    pub fn remove_attribute(&mut self, object: &ObjectRef, name: &str) -> Result<(), ModelError> {
        let attrs = self.object_mut(object)?.attributes_mut();
        let pos = attrs
            .iter()
            .position(|a| a.name == name)
            .ok_or_else(|| ModelError::not_found("attribute", name))?;
        attrs.remove(pos);
        Ok(())
    }

    pub fn rename_attribute(
        &mut self,
        object: &ObjectRef,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        let attrs = self.object_mut(object)?.attributes_mut();
        if old != new {
            ensure_unique(attrs.iter().map(|a| a.name.as_str()), new, "attribute")?;
        }
        find_attr_mut(attrs, old)?.name = new.to_string();
        Ok(())
    }

    pub fn set_attribute_type(
        &mut self,
        object: &ObjectRef,
        attribute: &str,
        ty: TypeDef,
    ) -> Result<(), ModelError> {
        find_attr_mut(self.object_mut(object)?.attributes_mut(), attribute)?.ty = ty;
        Ok(())
    }

    pub fn set_attribute_required(
        &mut self,
        object: &ObjectRef,
        attribute: &str,
        required: bool,
    ) -> Result<(), ModelError> {
        find_attr_mut(self.object_mut(object)?.attributes_mut(), attribute)?.required = required;
        Ok(())
    }

    // -- tabular sections ---------------------------------------------------

    pub fn add_tabular_section(
        &mut self,
        object: &ObjectRef,
        section: TabularDef,
    ) -> Result<(), ModelError> {
        check_name(&section.name)?;
        let sections = self.object_mut(object)?.tabular_sections_mut();
        ensure_unique(
            sections.iter().map(|s| s.name.as_str()),
            &section.name,
            "tabular section",
        )?;
        sections.push(section);
        Ok(())
    }

    pub fn remove_tabular_section(
        &mut self,
        object: &ObjectRef,
        name: &str,
    ) -> Result<(), ModelError> {
        let sections = self.object_mut(object)?.tabular_sections_mut();
        let pos = sections
            .iter()
            .position(|s| s.name == name)
            .ok_or_else(|| ModelError::not_found("tabular section", name))?;
        sections.remove(pos);
        Ok(())
    }

    pub fn rename_tabular_section(
        &mut self,
        object: &ObjectRef,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        let sections = self.object_mut(object)?.tabular_sections_mut();
        if old != new {
            ensure_unique(
                sections.iter().map(|s| s.name.as_str()),
                new,
                "tabular section",
            )?;
        }
        find_tabular_mut(sections, old)?.name = new.to_string();
        Ok(())
    }

    pub fn add_tabular_attribute(
        &mut self,
        object: &ObjectRef,
        section: &str,
        attribute: AttrDef,
    ) -> Result<(), ModelError> {
        check_name(&attribute.name)?;
        let sections = self.object_mut(object)?.tabular_sections_mut();
        let tabular = find_tabular_mut(sections, section)?;
        ensure_unique(
            tabular.attributes.iter().map(|a| a.name.as_str()),
            &attribute.name,
            "attribute",
        )?;
        tabular.attributes.push(attribute);
        Ok(())
    }

    pub fn remove_tabular_attribute(
        &mut self,
        object: &ObjectRef,
        section: &str,
        attribute: &str,
    ) -> Result<(), ModelError> {
        let sections = self.object_mut(object)?.tabular_sections_mut();
        let tabular = find_tabular_mut(sections, section)?;
        let pos = tabular
            .attributes
            .iter()
            .position(|a| a.name == attribute)
            .ok_or_else(|| ModelError::not_found("attribute", attribute))?;
        tabular.attributes.remove(pos);
        Ok(())
    }

    pub fn rename_tabular_attribute(
        &mut self,
        object: &ObjectRef,
        section: &str,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        let sections = self.object_mut(object)?.tabular_sections_mut();
        let tabular = find_tabular_mut(sections, section)?;
        if old != new {
            ensure_unique(
                tabular.attributes.iter().map(|a| a.name.as_str()),
                new,
                "attribute",
            )?;
        }
        find_attr_mut(&mut tabular.attributes, old)?.name = new.to_string();
        Ok(())
    }

    pub fn set_tabular_attribute_type(
        &mut self,
        object: &ObjectRef,
        section: &str,
        attribute: &str,
        ty: TypeDef,
    ) -> Result<(), ModelError> {
        let sections = self.object_mut(object)?.tabular_sections_mut();
        find_attr_mut(&mut find_tabular_mut(sections, section)?.attributes, attribute)?.ty = ty;
        Ok(())
    }

    pub fn set_tabular_attribute_required(
        &mut self,
        object: &ObjectRef,
        section: &str,
        attribute: &str,
        required: bool,
    ) -> Result<(), ModelError> {
        let sections = self.object_mut(object)?.tabular_sections_mut();
        find_attr_mut(
            &mut find_tabular_mut(sections, section)?.attributes,
            attribute,
        )?
        .required = required;
        Ok(())
    }

    // -- modules and forms --------------------------------------------------

    /// Set the object module source. An empty string means "no module".
    pub fn set_module(
        &mut self,
        object: &ObjectRef,
        module: impl Into<String>,
    ) -> Result<(), ModelError> {
        *self.object_mut(object)?.module_mut() = module.into();
        Ok(())
    }

    /// Object module source (empty when the object has no module).
    pub fn module(&self, object: &ObjectRef) -> Result<&str, ModelError> {
        match object {
            ObjectRef::Catalog(name) => self
                .catalog(name)
                .map(|c| c.module.as_str())
                .ok_or_else(|| ModelError::not_found("catalog", name)),
            ObjectRef::Document(name) => self
                .document(name)
                .map(|d| d.module.as_str())
                .ok_or_else(|| ModelError::not_found("document", name)),
        }
    }

    /// Add a form. Form names are unique per object; element names are unique
    /// within the form.
    pub fn add_form(&mut self, object: &ObjectRef, form: FormDef) -> Result<(), ModelError> {
        check_name(&form.name)?;
        Self::check_form_attr_names(&form.attributes)?;
        Self::check_form_command_names(&form.commands)?;
        for (index, element) in form.elements.iter().enumerate() {
            check_name(&element.name)?;
            ensure_unique(
                form.elements[..index].iter().map(|e| e.name.as_str()),
                &element.name,
                "form element",
            )?;
        }
        let forms = self.object_mut(object)?.forms_mut();
        ensure_unique(forms.iter().map(|f| f.name.as_str()), &form.name, "form")?;
        forms.push(form);
        Ok(())
    }

    pub fn remove_form(&mut self, object: &ObjectRef, name: &str) -> Result<(), ModelError> {
        let forms = self.object_mut(object)?.forms_mut();
        let pos = forms
            .iter()
            .position(|f| f.name == name)
            .ok_or_else(|| ModelError::not_found("form", name))?;
        forms.remove(pos);
        Ok(())
    }

    pub fn rename_form(
        &mut self,
        object: &ObjectRef,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        let forms = self.object_mut(object)?.forms_mut();
        if old != new {
            ensure_unique(forms.iter().map(|f| f.name.as_str()), new, "form")?;
        }
        find_form_mut(forms, old)?.name = new.to_string();
        Ok(())
    }

    /// Set the form module source. An empty string means "no module".
    pub fn set_form_module(
        &mut self,
        object: &ObjectRef,
        form: &str,
        module: impl Into<String>,
    ) -> Result<(), ModelError> {
        find_form_mut(self.object_mut(object)?.forms_mut(), form)?.module = module.into();
        Ok(())
    }

    /// Set the synonym (presentation) of a form.
    pub fn set_form_synonym(
        &mut self,
        object: &ObjectRef,
        form: &str,
        synonym: impl Into<String>,
    ) -> Result<(), ModelError> {
        find_form_mut(self.object_mut(object)?.forms_mut(), form)?.synonym = synonym.into();
        Ok(())
    }

    /// Change the kind of a form.
    pub fn set_form_kind(
        &mut self,
        object: &ObjectRef,
        form: &str,
        kind: FormKind,
    ) -> Result<(), ModelError> {
        find_form_mut(self.object_mut(object)?.forms_mut(), form)?.kind = kind;
        Ok(())
    }

    // -- form attributes -----------------------------------------------------

    fn check_form_attr_names(attributes: &[FormAttrDef]) -> Result<(), ModelError> {
        for (index, attribute) in attributes.iter().enumerate() {
            check_name(&attribute.name)?;
            ensure_unique(
                attributes[..index].iter().map(|a| a.name.as_str()),
                &attribute.name,
                "form attribute",
            )?;
        }
        Ok(())
    }

    pub fn add_form_attribute(
        &mut self,
        object: &ObjectRef,
        form: &str,
        attribute: FormAttrDef,
    ) -> Result<(), ModelError> {
        check_name(&attribute.name)?;
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        ensure_unique(
            form.attributes.iter().map(|a| a.name.as_str()),
            &attribute.name,
            "form attribute",
        )?;
        form.attributes.push(attribute);
        Ok(())
    }

    pub fn remove_form_attribute(
        &mut self,
        object: &ObjectRef,
        form: &str,
        attribute: &str,
    ) -> Result<(), ModelError> {
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        let pos = form
            .attributes
            .iter()
            .position(|a| a.name == attribute)
            .ok_or_else(|| ModelError::not_found("form attribute", attribute))?;
        form.attributes.remove(pos);
        Ok(())
    }

    pub fn rename_form_attribute(
        &mut self,
        object: &ObjectRef,
        form: &str,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        if old != new {
            ensure_unique(
                form.attributes.iter().map(|a| a.name.as_str()),
                new,
                "form attribute",
            )?;
        }
        let target = form
            .attributes
            .iter_mut()
            .find(|a| a.name == old)
            .ok_or_else(|| ModelError::not_found("form attribute", old))?;
        target.name = new.to_string();
        Ok(())
    }

    pub fn set_form_attribute_title(
        &mut self,
        object: &ObjectRef,
        form: &str,
        attribute: &str,
        title: impl Into<String>,
    ) -> Result<(), ModelError> {
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        let target = form
            .attributes
            .iter_mut()
            .find(|a| a.name == attribute)
            .ok_or_else(|| ModelError::not_found("form attribute", attribute))?;
        target.title = title.into();
        Ok(())
    }

    pub fn set_form_attribute_type_hint(
        &mut self,
        object: &ObjectRef,
        form: &str,
        attribute: &str,
        ty_hint: Option<String>,
    ) -> Result<(), ModelError> {
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        let target = form
            .attributes
            .iter_mut()
            .find(|a| a.name == attribute)
            .ok_or_else(|| ModelError::not_found("form attribute", attribute))?;
        target.ty_hint = ty_hint;
        Ok(())
    }

    pub fn set_form_attribute_main(
        &mut self,
        object: &ObjectRef,
        form: &str,
        attribute: &str,
        main: bool,
    ) -> Result<(), ModelError> {
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        let target = form
            .attributes
            .iter_mut()
            .find(|a| a.name == attribute)
            .ok_or_else(|| ModelError::not_found("form attribute", attribute))?;
        target.main = main;
        Ok(())
    }

    /// Replace the form attributes after validating every name for emptiness
    /// and uniqueness.
    pub fn set_form_attributes(
        &mut self,
        object: &ObjectRef,
        form: &str,
        attributes: Vec<FormAttrDef>,
    ) -> Result<(), ModelError> {
        Self::check_form_attr_names(&attributes)?;
        find_form_mut(self.object_mut(object)?.forms_mut(), form)?.attributes = attributes;
        Ok(())
    }

    // -- form commands -------------------------------------------------------

    fn check_form_command_names(commands: &[FormCommandDef]) -> Result<(), ModelError> {
        for (index, command) in commands.iter().enumerate() {
            check_name(&command.name)?;
            ensure_unique(
                commands[..index].iter().map(|c| c.name.as_str()),
                &command.name,
                "form command",
            )?;
        }
        Ok(())
    }

    pub fn add_form_command(
        &mut self,
        object: &ObjectRef,
        form: &str,
        command: FormCommandDef,
    ) -> Result<(), ModelError> {
        check_name(&command.name)?;
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        ensure_unique(
            form.commands.iter().map(|c| c.name.as_str()),
            &command.name,
            "form command",
        )?;
        form.commands.push(command);
        Ok(())
    }

    pub fn remove_form_command(
        &mut self,
        object: &ObjectRef,
        form: &str,
        command: &str,
    ) -> Result<(), ModelError> {
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        let pos = form
            .commands
            .iter()
            .position(|c| c.name == command)
            .ok_or_else(|| ModelError::not_found("form command", command))?;
        form.commands.remove(pos);
        Ok(())
    }

    pub fn rename_form_command(
        &mut self,
        object: &ObjectRef,
        form: &str,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        if old != new {
            ensure_unique(
                form.commands.iter().map(|c| c.name.as_str()),
                new,
                "form command",
            )?;
        }
        let target = form
            .commands
            .iter_mut()
            .find(|c| c.name == old)
            .ok_or_else(|| ModelError::not_found("form command", old))?;
        target.name = new.to_string();
        Ok(())
    }

    pub fn set_form_command_title(
        &mut self,
        object: &ObjectRef,
        form: &str,
        command: &str,
        title: impl Into<String>,
    ) -> Result<(), ModelError> {
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        let target = form
            .commands
            .iter_mut()
            .find(|c| c.name == command)
            .ok_or_else(|| ModelError::not_found("form command", command))?;
        target.title = title.into();
        Ok(())
    }

    pub fn set_form_command_action(
        &mut self,
        object: &ObjectRef,
        form: &str,
        command: &str,
        action: Option<String>,
    ) -> Result<(), ModelError> {
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        let target = form
            .commands
            .iter_mut()
            .find(|c| c.name == command)
            .ok_or_else(|| ModelError::not_found("form command", command))?;
        target.action = action;
        Ok(())
    }

    /// Replace the form commands after validating every name for emptiness and
    /// uniqueness.
    pub fn set_form_commands(
        &mut self,
        object: &ObjectRef,
        form: &str,
        commands: Vec<FormCommandDef>,
    ) -> Result<(), ModelError> {
        Self::check_form_command_names(&commands)?;
        find_form_mut(self.object_mut(object)?.forms_mut(), form)?.commands = commands;
        Ok(())
    }

    /// Replace the form elements after validating every name for emptiness and
    /// uniqueness.
    pub fn set_form_elements(
        &mut self,
        object: &ObjectRef,
        form: &str,
        elements: Vec<FormElementDef>,
    ) -> Result<(), ModelError> {
        for (index, element) in elements.iter().enumerate() {
            check_name(&element.name)?;
            ensure_unique(
                elements[..index].iter().map(|e| e.name.as_str()),
                &element.name,
                "form element",
            )?;
        }
        find_form_mut(self.object_mut(object)?.forms_mut(), form)?.elements = elements;
        Ok(())
    }

    pub fn add_form_element(
        &mut self,
        object: &ObjectRef,
        form: &str,
        element: FormElementDef,
    ) -> Result<(), ModelError> {
        check_name(&element.name)?;
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        ensure_unique(
            form.elements.iter().map(|e| e.name.as_str()),
            &element.name,
            "form element",
        )?;
        form.elements.push(element);
        Ok(())
    }

    pub fn remove_form_element(
        &mut self,
        object: &ObjectRef,
        form: &str,
        element: &str,
    ) -> Result<(), ModelError> {
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        let pos = form
            .elements
            .iter()
            .position(|e| e.name == element)
            .ok_or_else(|| ModelError::not_found("form element", element))?;
        form.elements.remove(pos);
        Ok(())
    }

    pub fn rename_form_element(
        &mut self,
        object: &ObjectRef,
        form: &str,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        if old != new {
            ensure_unique(
                form.elements.iter().map(|e| e.name.as_str()),
                new,
                "form element",
            )?;
        }
        find_element_mut(&mut form.elements, old)?.name = new.to_string();
        Ok(())
    }

    pub fn set_form_element_data_path(
        &mut self,
        object: &ObjectRef,
        form: &str,
        element: &str,
        data_path: Option<String>,
    ) -> Result<(), ModelError> {
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        find_element_mut(&mut form.elements, element)?.data_path = data_path;
        Ok(())
    }

    pub fn set_form_element_title(
        &mut self,
        object: &ObjectRef,
        form: &str,
        element: &str,
        title: Option<String>,
    ) -> Result<(), ModelError> {
        let form = find_form_mut(self.object_mut(object)?.forms_mut(), form)?;
        find_element_mut(&mut form.elements, element)?.title = title;
        Ok(())
    }

    // -- preserved (unmodeled) objects --------------------------------------

    pub fn preserved_object(&self, name: &str) -> Option<&PreservedObject> {
        self.preserved_objects.iter().find(|p| p.name == name)
    }

    fn update_preserved_object<F>(&mut self, name: &str, edit: F) -> Result<(), ModelError>
    where
        F: FnOnce(&mut meta::MetadataObject) -> Result<(), ModelError>,
    {
        let pos = self
            .preserved_objects
            .iter()
            .position(|p| p.name == name)
            .ok_or_else(|| ModelError::NotFound {
                kind: "object".into(),
                name: name.to_string(),
            })?;
        let source_arc = self.preserved_objects[pos]
            .to_metadata_arc()
            .ok_or_else(|| ModelError::NotFound {
                kind: "object".into(),
                name: name.to_string(),
            })?;
        let mut object = (*source_arc).clone();
        edit(&mut object)?;
        self.preserved_objects[pos] = PreservedObject::from_metadata(&object)
            .ok_or_else(|| ModelError::NotFound {
                kind: "object".into(),
                name: name.to_string(),
            })?;
        Ok(())
    }

    pub fn add_preserved_attribute(
        &mut self,
        object: &str,
        attribute: AttrDef,
    ) -> Result<(), ModelError> {
        check_name(&attribute.name)?;
        self.update_preserved_object(object, |meta| {
            ensure_unique(
                meta.attributes.iter().map(|a| a.name.as_str()),
                &attribute.name,
                "attribute",
            )?;
            meta.attributes.push(attr_to_meta(&attribute));
            Ok(())
        })
    }

    pub fn remove_preserved_attribute(
        &mut self,
        object: &str,
        attribute: &str,
    ) -> Result<(), ModelError> {
        self.update_preserved_object(object, |meta| {
            let pos = meta
                .attributes
                .iter()
                .position(|a| a.name == attribute)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "attribute".into(),
                    name: attribute.to_string(),
                })?;
            meta.attributes.remove(pos);
            Ok(())
        })
    }

    pub fn rename_preserved_attribute(
        &mut self,
        object: &str,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        self.update_preserved_object(object, |meta| {
            if old != new {
                ensure_unique(
                    meta.attributes.iter().map(|a| a.name.as_str()),
                    new,
                    "attribute",
                )?;
            }
            let attribute = meta
                .attributes
                .iter_mut()
                .find(|a| a.name == old)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "attribute".into(),
                    name: old.to_string(),
                })?;
            attribute.name = new.to_string();
            Ok(())
        })
    }

    pub fn set_preserved_attribute_synonym(
        &mut self,
        object: &str,
        attribute: &str,
        synonym: &str,
    ) -> Result<(), ModelError> {
        self.update_preserved_object(object, |meta| {
            let target = meta
                .attributes
                .iter_mut()
                .find(|a| a.name == attribute)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "attribute".into(),
                    name: attribute.to_string(),
                })?;
            target.synonym = synonym.to_string();
            Ok(())
        })
    }

    pub fn set_preserved_attribute_synonym_value(
        &mut self,
        object: &str,
        attribute: &str,
        synonym: &str,
    ) -> Result<(), ModelError> {
        self.set_preserved_attribute_synonym(object, attribute, synonym)
    }

    pub fn set_preserved_attribute_type(
        &mut self,
        object: &str,
        attribute: &str,
        ty: TypeDef,
    ) -> Result<(), ModelError> {
        self.update_preserved_object(object, |meta| {
            let target = meta
                .attributes
                .iter_mut()
                .find(|a| a.name == attribute)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "attribute".into(),
                    name: attribute.to_string(),
                })?;
            target.ty = type_to_meta(&ty);
            Ok(())
        })
    }

    pub fn set_preserved_object_module(
        &mut self,
        object: &str,
        module: &str,
    ) -> Result<(), ModelError> {
        self.update_preserved_object(object, |meta| {
            meta.module = module.to_string();
            Ok(())
        })
    }

    pub fn add_preserved_tabular_section(
        &mut self,
        object: &str,
        section: TabularDef,
    ) -> Result<(), ModelError> {
        check_name(&section.name)?;
        self.update_preserved_object(object, |meta| {
            ensure_unique(
                meta.tabular_sections.iter().map(|s| s.name.as_str()),
                &section.name,
                "tabular section",
            )?;
            meta.tabular_sections.push(tabular_to_meta(&section));
            Ok(())
        })
    }

    pub fn remove_preserved_tabular_section(
        &mut self,
        object: &str,
        section: &str,
    ) -> Result<(), ModelError> {
        self.update_preserved_object(object, |meta| {
            let pos = meta
                .tabular_sections
                .iter()
                .position(|s| s.name == section)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "tabular section".into(),
                    name: section.to_string(),
                })?;
            meta.tabular_sections.remove(pos);
            Ok(())
        })
    }

    pub fn rename_preserved_tabular_section(
        &mut self,
        object: &str,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        self.update_preserved_object(object, |meta| {
            if old != new {
                ensure_unique(
                    meta.tabular_sections.iter().map(|s| s.name.as_str()),
                    new,
                    "tabular section",
                )?;
            }
            let section = meta
                .tabular_sections
                .iter_mut()
                .find(|s| s.name == old)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "tabular section".into(),
                    name: old.to_string(),
                })?;
            section.name = new.to_string();
            Ok(())
        })
    }

    pub fn set_preserved_tabular_section_synonym(
        &mut self,
        object: &str,
        section: &str,
        synonym: &str,
    ) -> Result<(), ModelError> {
        self.update_preserved_object(object, |meta| {
            let target = meta
                .tabular_sections
                .iter_mut()
                .find(|s| s.name == section)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "tabular section".into(),
                    name: section.to_string(),
                })?;
            target.synonym = synonym.to_string();
            Ok(())
        })
    }

    fn update_preserved_section<F>(
        &mut self,
        object: &str,
        section: &str,
        edit: F,
    ) -> Result<(), ModelError>
    where
        F: FnOnce(&mut meta::TabularSection) -> Result<(), ModelError>,
    {
        let section = section.to_string();
        self.update_preserved_object(object, |meta| {
            let target = meta
                .tabular_sections
                .iter_mut()
                .find(|s| s.name == section)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "tabular section".into(),
                    name: section.clone(),
                })?;
            edit(target)
        })
    }

    pub fn add_preserved_tabular_attribute(
        &mut self,
        object: &str,
        section: &str,
        attribute: AttrDef,
    ) -> Result<(), ModelError> {
        check_name(&attribute.name)?;
        self.update_preserved_section(object, section, |ts| {
            ensure_unique(
                ts.attributes.iter().map(|a| a.name.as_str()),
                &attribute.name,
                "attribute",
            )?;
            ts.attributes.push(attr_to_meta(&attribute));
            Ok(())
        })
    }

    pub fn remove_preserved_tabular_attribute(
        &mut self,
        object: &str,
        section: &str,
        attribute: &str,
    ) -> Result<(), ModelError> {
        self.update_preserved_section(object, section, |ts| {
            let pos = ts
                .attributes
                .iter()
                .position(|a| a.name == attribute)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "attribute".into(),
                    name: attribute.to_string(),
                })?;
            ts.attributes.remove(pos);
            Ok(())
        })
    }

    pub fn rename_preserved_tabular_attribute(
        &mut self,
        object: &str,
        section: &str,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        self.update_preserved_section(object, section, |ts| {
            if old != new {
                ensure_unique(
                    ts.attributes.iter().map(|a| a.name.as_str()),
                    new,
                    "attribute",
                )?;
            }
            let attribute = ts
                .attributes
                .iter_mut()
                .find(|a| a.name == old)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "attribute".into(),
                    name: old.to_string(),
                })?;
            attribute.name = new.to_string();
            Ok(())
        })
    }

    pub fn set_preserved_tabular_attribute_synonym(
        &mut self,
        object: &str,
        section: &str,
        attribute: &str,
        synonym: &str,
    ) -> Result<(), ModelError> {
        self.update_preserved_section(object, section, |ts| {
            let target = ts
                .attributes
                .iter_mut()
                .find(|a| a.name == attribute)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "attribute".into(),
                    name: attribute.to_string(),
                })?;
            target.synonym = synonym.to_string();
            Ok(())
        })
    }

    pub fn set_preserved_tabular_attribute_type(
        &mut self,
        object: &str,
        section: &str,
        attribute: &str,
        ty: TypeDef,
    ) -> Result<(), ModelError> {
        self.update_preserved_section(object, section, |ts| {
            let target = ts
                .attributes
                .iter_mut()
                .find(|a| a.name == attribute)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "attribute".into(),
                    name: attribute.to_string(),
                })?;
            target.ty = type_to_meta(&ty);
            Ok(())
        })
    }

    pub fn set_preserved_tabular_attribute_required(
        &mut self,
        object: &str,
        section: &str,
        attribute: &str,
        required: bool,
    ) -> Result<(), ModelError> {
        self.update_preserved_section(object, section, |ts| {
            let target = ts
                .attributes
                .iter_mut()
                .find(|a| a.name == attribute)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "attribute".into(),
                    name: attribute.to_string(),
                })?;
            target.required = required;
            Ok(())
        })
    }

    fn update_preserved_form<F>(
        &mut self,
        object: &str,
        form_name: &str,
        edit: F,
    ) -> Result<(), ModelError>
    where
        F: FnOnce(&mut meta::FormMeta) -> Result<(), ModelError>,
    {
        let form_name = form_name.to_string();
        self.update_preserved_object(object, |meta| {
            let form = meta
                .forms
                .iter_mut()
                .find(|f| f.name == form_name)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "form".into(),
                    name: form_name.clone(),
                })?;
            edit(form)
        })
    }

    pub fn add_preserved_form_element(
        &mut self,
        object: &str,
        form: &str,
        element: &str,
        tag: i64,
    ) -> Result<(), ModelError> {
        check_name(element)?;
        self.update_preserved_form(object, form, |f| {
            let layout = f.layout.get_or_insert_with(Default::default);
            ensure_unique(
                layout.elements.iter().map(|e| e.name.as_str()),
                element,
                "form element",
            )?;
            layout
                .elements
                .push(meta::form_layout::FormLayoutElement {
                    tag,
                    name: element.to_string(),
                    ..Default::default()
                });
            Ok(())
        })
    }

    pub fn remove_preserved_form_element(
        &mut self,
        object: &str,
        form: &str,
        element: &str,
    ) -> Result<(), ModelError> {
        self.update_preserved_form(object, form, |f| {
            let layout = f.layout.as_mut().ok_or_else(|| ModelError::NotFound {
                kind: "form element".into(),
                name: element.to_string(),
            })?;
            let pos = layout
                .elements
                .iter()
                .position(|e| e.name == element)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "form element".into(),
                    name: element.to_string(),
                })?;
            layout.elements.remove(pos);
            for item in &mut layout.elements {
                if let Some(parent) = item.parent {
                    if parent == pos {
                        item.parent = None;
                    } else if parent > pos {
                        item.parent = Some(parent - 1);
                    }
                }
            }
            Ok(())
        })
    }

    pub fn rename_preserved_form_element(
        &mut self,
        object: &str,
        form: &str,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        self.update_preserved_form(object, form, |f| {
            let layout = f.layout.as_mut().ok_or_else(|| ModelError::NotFound {
                kind: "form element".into(),
                name: old.to_string(),
            })?;
            if old != new {
                ensure_unique(
                    layout.elements.iter().map(|e| e.name.as_str()),
                    new,
                    "form element",
                )?;
            }
            let element = layout
                .elements
                .iter_mut()
                .find(|e| e.name == old)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "form element".into(),
                    name: old.to_string(),
                })?;
            element.name = new.to_string();
            Ok(())
        })
    }

    pub fn set_preserved_form_element_tag(
        &mut self,
        object: &str,
        form: &str,
        element: &str,
        tag: i64,
    ) -> Result<(), ModelError> {
        self.update_preserved_form(object, form, |f| {
            let layout = f.layout.as_mut().ok_or_else(|| ModelError::NotFound {
                kind: "form element".into(),
                name: element.to_string(),
            })?;
            let target = layout
                .elements
                .iter_mut()
                .find(|e| e.name == element)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "form element".into(),
                    name: element.to_string(),
                })?;
            target.tag = tag;
            Ok(())
        })
    }

    pub fn add_preserved_form(
        &mut self,
        object: &str,
        name: &str,
    ) -> Result<(), ModelError> {
        check_name(name)?;
        self.update_preserved_object(object, |meta| {
            ensure_unique(meta.forms.iter().map(|f| f.name.as_str()), name, "form")?;
            meta.forms.push(meta::FormMeta {
                name: name.to_string(),
                kind: meta::FormKind::Item,
                module: String::new(),
                layout: None,
            });
            Ok(())
        })
    }

    pub fn remove_preserved_form(
        &mut self,
        object: &str,
        form_name: &str,
    ) -> Result<(), ModelError> {
        self.update_preserved_object(object, |meta| {
            let pos = meta
                .forms
                .iter()
                .position(|f| f.name == form_name)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "form".into(),
                    name: form_name.to_string(),
                })?;
            meta.forms.remove(pos);
            Ok(())
        })
    }

    pub fn rename_preserved_form(
        &mut self,
        object: &str,
        old: &str,
        new: &str,
    ) -> Result<(), ModelError> {
        check_name(new)?;
        self.update_preserved_object(object, |meta| {
            if old != new {
                ensure_unique(
                    meta.forms.iter().map(|f| f.name.as_str()),
                    new,
                    "form",
                )?;
            }
            let form = meta
                .forms
                .iter_mut()
                .find(|f| f.name == old)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "form".into(),
                    name: old.to_string(),
                })?;
            form.name = new.to_string();
            Ok(())
        })
    }

    pub fn set_preserved_form_module(
        &mut self,
        object: &str,
        form_name: &str,
        module: &str,
    ) -> Result<(), ModelError> {
        self.update_preserved_object(object, |meta| {
            let form = meta
                .forms
                .iter_mut()
                .find(|f| f.name == form_name)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "form".into(),
                    name: form_name.to_string(),
                })?;
            form.module = module.to_string();
            if let Some(layout) = &mut form.layout {
                layout.module = module.to_string();
            }
            Ok(())
        })
    }

    pub fn set_preserved_attribute_required(
        &mut self,
        object: &str,
        attribute: &str,
        required: bool,
    ) -> Result<(), ModelError> {
        self.update_preserved_object(object, |meta| {
            let target = meta
                .attributes
                .iter_mut()
                .find(|a| a.name == attribute)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "attribute".into(),
                    name: attribute.to_string(),
                })?;
            target.required = required;
            Ok(())
        })
    }

    // -- conversion ---------------------------------------------------------

    /// Import the real or demo configuration into the editable model.
    ///
    /// Catalogs, documents, accumulation registers and information registers
    /// are imported; other object kinds are dropped. Object modules and forms
    /// are imported. Register attributes become dimensions/resources (see
    /// [`register_fields_from_meta`]); an accumulation register's kind cannot be
    /// recovered and defaults to [`AccKind::Balances`], and register forms,
    /// modules and tabular sections are dropped. Document `number_length` and
    /// `number_auto` and catalog `number_length` (as the code length) are kept;
    /// the numbering periodicity is not in `meta` and defaults to
    /// [`NumberPeriodicity::NonPeriodic`]. Within an object the following
    /// `meta` fields are dropped: attribute `role`, `periodic`, and string
    /// lengths / number lengths (see [`TypeDef`]). Form attributes, commands
    /// and basic UI elements (field/group/button/table/label/decoration/...) are
    /// imported from the decoded form layout ([`meta::FormMeta::layout`] /
    /// [`crate::meta::form_layout`]) when available; form synonym/parameters
    /// and tabular attribute columns are not modeled, and a form without a
    /// layout keeps empty attribute/command/element lists. The configuration
    /// `version` and `subsystems` are not modeled either.
    pub fn from_configuration(config: &meta::Configuration) -> ConfigModel {
        let mut model = ConfigModel::new(config.name.clone(), config.synonym.clone());
        for object in &config.objects {
            let attributes = object.attributes.iter().map(attr_from_meta).collect();
            let tabular_sections = object
                .tabular_sections
                .iter()
                .map(tabular_from_meta)
                .collect();
            let forms = object.forms.iter().map(form_from_meta).collect();
            match object.kind {
                ObjectKind::Catalog => {
                    if let Some(p) = PreservedObject::from_meta(object) {
                        model.source_objects.push(p);
                    }
                    model.catalogs.push(CatalogDef {
                    name: object.name.clone(),
                    synonym: object.synonym.clone(),
                    module: object.module.clone(),
                    attributes,
                    tabular_sections,
                    forms,
                    code_length: object.number_length as usize,
                    });
                }
                ObjectKind::Document => {
                    if let Some(p) = PreservedObject::from_meta(object) {
                        model.source_objects.push(p);
                    }
                    model.documents.push(DocumentDef {
                    name: object.name.clone(),
                    synonym: object.synonym.clone(),
                    module: object.module.clone(),
                    attributes,
                    tabular_sections,
                    forms,
                    posting: object.posting,
                    number_length: object.number_length as usize,
                    number_auto: object.number_auto,
                    // `meta::MetadataObject` has no numbering periodicity.
                    number_periodicity: NumberPeriodicity::NonPeriodic,
                    });
                }
                ObjectKind::AccumulationRegister => {
                    if let Some(p) = PreservedObject::from_meta(object) {
                        model.source_objects.push(p);
                    }
                    let (dimensions, resources) = register_fields_from_meta(&object.attributes);
                    model.accumulation_registers.push(AccumulationRegisterDef {
                        name: object.name.clone(),
                        synonym: object.synonym.clone(),
                        // `meta::MetadataObject` has no accumulation kind, so
                        // the original Balances/Turnovers setting is lost.
                        kind: AccKind::Balances,
                        dimensions,
                        resources,
                    });
                }
                ObjectKind::InformationRegister => {
                    if let Some(p) = PreservedObject::from_meta(object) {
                        model.source_objects.push(p);
                    }
                    let (dimensions, resources) = register_fields_from_meta(&object.attributes);
                    model.information_registers.push(InformationRegisterDef {
                        name: object.name.clone(),
                        synonym: object.synonym.clone(),
                        periodic: object.periodic,
                        dimensions,
                        resources,
                    });
                }
                _ => {
                    if let Some(preserved) = PreservedObject::from_meta(object) {
                        model.preserved_objects.push(preserved);
                    }
                }
            }
        }
        model.common_modules = config.common_modules.clone();
        let manager = rights::RightsManager::from_configuration(config);
        for role_name in manager.role_names() {
            if let Some(role) = manager.role(role_name) {
                model.roles.push(RoleDef::from_rights_role(role));
            }
        }
        model
    }

    /// Export the editable model to `meta::Configuration` (best effort).
    ///
    /// Catalogs are emitted before documents, then accumulation and
    /// information registers, so the original interleaved object order of an
    /// imported configuration is not restored. Register dimensions are emitted
    /// before resources with explicit roles, losing their original
    /// interleaving; the accumulation kind is dropped because
    /// `meta::MetadataObject` has no field for it. `version`
    /// and `subsystems` are empty, and object flags other than document
    /// `posting`, `number_length`, `number_auto` and catalog `code_length`
    /// (exported as `number_length`) are reset to their defaults. Object
    /// modules and form names and
    /// kinds are exported; a form's synonym, module and elements cannot
    /// round-trip because `meta::FormMeta` has no fields for them, and
    /// [`FormKind::Other`] is mapped to the closest standard kind by name.
    pub fn to_configuration(&self) -> meta::Configuration {
        let mut objects = Vec::with_capacity(self.catalogs.len() + self.documents.len());
        let sources: Vec<std::sync::Arc<meta::MetadataObject>> = self
            .source_objects
            .iter()
            .filter_map(|p| p.to_metadata_arc())
            .collect();
        let source_for = |kind: &ObjectKind, name: &str| -> Option<&meta::MetadataObject> {
            sources
                .iter()
                .find(|o| &o.kind == kind && o.name.eq_ignore_ascii_case(name))
                .map(|o| o.as_ref())
        };
        for catalog in &self.catalogs {
            let source = source_for(&ObjectKind::Catalog, &catalog.name);
            objects.push(meta::MetadataObject {
                name: catalog.name.clone(),
                synonym: catalog.synonym.clone(),
                kind: ObjectKind::Catalog,
                attributes: catalog.attributes.iter().map(attr_to_meta).collect(),
                tabular_sections: catalog
                    .tabular_sections
                    .iter()
                    .map(tabular_to_meta)
                    .collect(),
                forms: merge_forms(source, &catalog.forms),
                module: catalog.module.clone(),
                posting: false,
                number_length: catalog.code_length as u32,
                number_auto: false,
                periodic: false,
            });
        }
        for document in &self.documents {
            let source = source_for(&ObjectKind::Document, &document.name);
            objects.push(meta::MetadataObject {
                name: document.name.clone(),
                synonym: document.synonym.clone(),
                kind: ObjectKind::Document,
                attributes: document.attributes.iter().map(attr_to_meta).collect(),
                tabular_sections: document
                    .tabular_sections
                    .iter()
                    .map(tabular_to_meta)
                    .collect(),
                forms: merge_forms(source, &document.forms),
                module: document.module.clone(),
                posting: document.posting,
                number_length: document.number_length as u32,
                number_auto: document.number_auto,
                periodic: false,
            });
        }
        for register in &self.accumulation_registers {
            let source = source_for(&ObjectKind::AccumulationRegister, &register.name);
            if let Some(original) =
                source.filter(|s| accumulation_register_matches(s, register))
            {
                objects.push(original.clone());
                continue;
            }
            objects.push(meta::MetadataObject {
                name: register.name.clone(),
                synonym: register.synonym.clone(),
                kind: ObjectKind::AccumulationRegister,
                attributes: register_attributes_to_meta(&register.dimensions, &register.resources),
                tabular_sections: source
                    .map(|s| s.tabular_sections.clone())
                    .unwrap_or_default(),
                forms: source.map(|s| s.forms.clone()).unwrap_or_default(),
                module: source.map(|s| s.module.clone()).unwrap_or_default(),
                posting: false,
                number_length: 0,
                number_auto: false,
                // The accumulation kind cannot be represented.
                periodic: false,
            });
        }
        for register in &self.information_registers {
            let source = source_for(&ObjectKind::InformationRegister, &register.name);
            if let Some(original) =
                source.filter(|s| information_register_matches(s, register))
            {
                objects.push(original.clone());
                continue;
            }
            objects.push(meta::MetadataObject {
                name: register.name.clone(),
                synonym: register.synonym.clone(),
                kind: ObjectKind::InformationRegister,
                attributes: register_attributes_to_meta(&register.dimensions, &register.resources),
                tabular_sections: source
                    .map(|s| s.tabular_sections.clone())
                    .unwrap_or_default(),
                forms: source.map(|s| s.forms.clone()).unwrap_or_default(),
                module: source.map(|s| s.module.clone()).unwrap_or_default(),
                posting: false,
                number_length: 0,
                number_auto: false,
                periodic: register.periodic,
            });
        }
        for preserved in &self.preserved_objects {
            if let Some(object) = preserved.to_metadata() {
                objects.push(object);
            }
        }
        let _ = &sources;
        let mut metadata_refs = Vec::new();
        let mut role_guids: Vec<String> = Vec::with_capacity(self.roles.len());
        for (index, role) in self.roles.iter().enumerate() {
            let guid = format!("model-role-{}-{}", index, role.name);
            metadata_refs.push(meta::MetadataRef {
                guid: guid.clone(),
                kind_code: 6,
                name: role.name.clone(),
                synonym: String::new(),
            });
            role_guids.push(guid);
        }
        let mut object_extras: std::collections::HashMap<String, meta::ObjectExtras> =
            Default::default();
        if !self.roles.is_empty() {
            let mut existing_names: Vec<String> = Vec::new();
            existing_names.extend(self.catalogs.iter().map(|c| c.name.clone()));
            existing_names.extend(self.documents.iter().map(|d| d.name.clone()));
            existing_names.extend(
                self.accumulation_registers
                    .iter()
                    .map(|r| r.name.clone()),
            );
            existing_names.extend(self.information_registers.iter().map(|r| r.name.clone()));
            existing_names.extend(self.preserved_objects.iter().map(|p| p.name.clone()));
            for (index, role) in self.roles.iter().enumerate() {
                let role_guid = &role_guids[index];
                for (object_name, granted) in &role.objects {
                    let wanted = object_name.to_lowercase();
                    let Some(actual) = existing_names
                        .iter()
                        .find(|name| name.to_lowercase() == wanted)
                    else {
                        continue;
                    };
                    let mut guid_rights: Vec<String> = Vec::new();
                    for right in granted {
                        if let Some(guid) = rights::right_to_guid(*right) {
                            if !guid_rights.iter().any(|existing| existing == guid) {
                                guid_rights.push(guid.to_string());
                            }
                        }
                    }
                    if guid_rights.is_empty() {
                        continue;
                    }
                    object_extras
                        .entry(actual.clone())
                        .or_default()
                        .rights
                        .push(meta::RoleRights {
                            role_guid: role_guid.clone(),
                            role_name: role.name.clone(),
                            granted_rights: guid_rights,
                        });
                }
            }
        }
        meta::Configuration {
            name: self.name.clone(),
            synonym: self.synonym.clone(),
            version: String::new(),
            objects,
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs,
            object_extras,
            common_modules: self.common_modules.clone(),
            templates: Vec::new(),
        }
    }

    // -- persistence --------------------------------------------------------

    /// Serialize to the line-based text format (see the module docs).
    pub fn save_to_str(&self) -> String {
        let mut out = String::new();
        out.push_str(FORMAT_HEADER);
        out.push('\n');
        out.push_str(&format!("name {}\n", escape(&self.name)));
        out.push_str(&format!("synonym {}\n", escape(&self.synonym)));
        for catalog in &self.catalogs {
            out.push_str(&format!("catalog {}\n", escape(&catalog.name)));
            out.push_str(&format!("  synonym {}\n", escape(&catalog.synonym)));
            out.push_str(&format!("  code_length {}\n", catalog.code_length));
            write_module(&mut out, "  ", &catalog.module);
            for attribute in &catalog.attributes {
                write_attr(&mut out, "  ", attribute);
            }
            for section in &catalog.tabular_sections {
                write_tabular(&mut out, "  ", section);
            }
            for form in &catalog.forms {
                write_form(&mut out, "  ", form);
            }
        }
        for document in &self.documents {
            out.push_str(&format!("document {}\n", escape(&document.name)));
            out.push_str(&format!("  synonym {}\n", escape(&document.synonym)));
            out.push_str(&format!("  posting {}\n", document.posting));
            out.push_str(&format!("  number_length {}\n", document.number_length));
            out.push_str(&format!("  number_auto {}\n", document.number_auto));
            out.push_str(&format!(
                "  number_periodicity {}\n",
                number_periodicity_to_text(document.number_periodicity)
            ));
            write_module(&mut out, "  ", &document.module);
            for attribute in &document.attributes {
                write_attr(&mut out, "  ", attribute);
            }
            for section in &document.tabular_sections {
                write_tabular(&mut out, "  ", section);
            }
            for form in &document.forms {
                write_form(&mut out, "  ", form);
            }
        }
        for register in &self.accumulation_registers {
            write_accumulation_register(&mut out, register);
        }
        for register in &self.information_registers {
            write_information_register(&mut out, register);
        }
        for rule in &self.posting_rules {
            write_posting_rule(&mut out, rule);
        }
        for role in &self.roles {
            out.push_str(&format!("role {}\n", escape(&role.name)));
            for (object, granted) in &role.objects {
                let mut list = granted.clone();
                list.sort();
                list.dedup();
                for right in list {
                    out.push_str(&format!(
                        "  grant {} {}\n",
                        escape(object),
                        right.as_str()
                    ));
                }
            }
            let mut global = role.global.clone();
            global.sort();
            global.dedup();
            for right in global {
                out.push_str(&format!("  global {}\n", right.as_str()));
            }
            for (object, expressions) in &role.restrictions {
                for expression in expressions {
                    out.push_str(&format!(
                        "  restriction {}\t{}\n",
                        escape(object),
                        escape(expression)
                    ));
                }
            }
        }
        for user in &self.users {
            out.push_str(&format!("user {}\n", escape(&user.name)));
            out.push_str(&format!("  full_name {}\n", escape(&user.full_name)));
            for role in &user.roles {
                out.push_str(&format!("  role {}\n", escape(role)));
            }
            out.push_str(&format!("  disabled {}\n", user.disabled));
            if !user.password_hash.is_empty() {
                out.push_str(&format!("  password_hash {}\n", user.password_hash));
                out.push_str(&format!("  password_salt {}\n", user.password_salt));
                out.push_str(&format!(
                    "  password_iterations {}\n",
                    user.password_iterations
                ));
            }
        }
        for module in &self.common_modules {
            out.push_str(&format!("common_module {}\n", escape(&module.name)));
            out.push_str(&format!("  synonym {}\n", escape(&module.synonym)));
            out.push_str(&format!("  server {}\n", module.server));
            out.push_str(&format!("  server_call {}\n", module.server_call));
            out.push_str(&format!("  client {}\n", module.client));
            out.push_str(&format!(
                "  external_connection {}\n",
                module.external_connection
            ));
            out.push_str(&format!("  privileged {}\n", module.privileged));
            out.push_str(&format!("  global {}\n", module.global));
            out.push_str(&format!(
                "  return_values_reuse {}\n",
                module.return_values_reuse
            ));
            write_module(&mut out, "  ", &module.module);
        }
        for source in &self.source_objects {
            out.push_str(&format!("source {}\n", encode_hex(source.raw.as_bytes())));
        }
        for preserved in &self.preserved_objects {
            out.push_str(&format!(
                "preserved {}\n",
                encode_hex(preserved.raw.as_bytes())
            ));
        }
        out
    }

    /// Parse the line-based text format. Errors carry the 1-based line number.
    pub fn load_from_str(text: &str) -> Result<ConfigModel, String> {
        let mut parser = Parser::new();
        for (index, raw) in text.lines().enumerate() {
            parser.line(index + 1, raw)?;
        }
        parser.finish()
    }

    pub fn save_to_file(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        std::fs::write(path, self.save_to_str())
    }

    pub fn load_from_file(path: impl AsRef<Path>) -> Result<ConfigModel, String> {
        let path = path.as_ref();
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("{}: {}", path.display(), e))?;
        ConfigModel::load_from_str(&text)
    }
}

// ---------------------------------------------------------------------------
// meta conversion helpers
// ---------------------------------------------------------------------------

fn type_from_meta(ty: &meta::TypeDef) -> TypeDef {
    match ty {
        meta::TypeDef::String { .. } => TypeDef::String,
        meta::TypeDef::Number { length, precision } => TypeDef::Number {
            precision: *length,
            scale: *precision,
        },
        meta::TypeDef::Date | meta::TypeDef::DateOnly => TypeDef::Date,
        meta::TypeDef::Boolean => TypeDef::Bool,
        meta::TypeDef::Ref { object } => TypeDef::Ref { to: object.clone() },
        meta::TypeDef::Uuid | meta::TypeDef::Any => TypeDef::Any,
    }
}

fn type_to_meta(ty: &TypeDef) -> meta::TypeDef {
    match ty {
        TypeDef::String => meta::TypeDef::String { length: 0 },
        TypeDef::Number { precision, scale } => meta::TypeDef::Number {
            length: *precision,
            precision: *scale,
        },
        TypeDef::Date => meta::TypeDef::Date,
        TypeDef::Bool => meta::TypeDef::Boolean,
        TypeDef::Ref { to } => meta::TypeDef::Ref { object: to.clone() },
        TypeDef::Any => meta::TypeDef::Any,
    }
}

/// `true` when the modeled accumulation register still matches the imported
/// metadata object's fields, so its original metadata (attribute order and
/// roles, forms, module) can be kept verbatim.
fn accumulation_register_matches(
    source: &meta::MetadataObject,
    register: &AccumulationRegisterDef,
) -> bool {
    source.kind == meta::ObjectKind::AccumulationRegister
        && source.synonym == register.synonym
        && source.name == register.name
        && register_fields_from_meta(&source.attributes)
            == (
                register.dimensions.clone(),
                register.resources.clone(),
            )
}

fn information_register_matches(
    source: &meta::MetadataObject,
    register: &InformationRegisterDef,
) -> bool {
    source.kind == meta::ObjectKind::InformationRegister
        && source.synonym == register.synonym
        && source.name == register.name
        && source.periodic == register.periodic
        && register_fields_from_meta(&source.attributes)
            == (
                register.dimensions.clone(),
                register.resources.clone(),
            )
}

fn attr_from_meta(attr: &meta::Attribute) -> AttrDef {
    AttrDef {
        name: attr.name.clone(),
        synonym: attr.synonym.clone(),
        ty: type_from_meta(&attr.ty),
        required: attr.required,
    }
}

fn attr_to_meta(attr: &AttrDef) -> meta::Attribute {
    attr_to_meta_with_role(attr, meta::AttributeRole::Attribute)
}

fn attr_to_meta_with_role(attr: &AttrDef, role: meta::AttributeRole) -> meta::Attribute {
    meta::Attribute {
        name: attr.name.clone(),
        synonym: attr.synonym.clone(),
        ty: type_to_meta(&attr.ty),
        required: attr.required,
        role,
    }
}

/// Split register attributes into dimensions and resources.
///
/// An explicit `Dimension`/`Resource` role wins. Attributes with the default
/// `Attribute` role (as the 1CD loader leaves them) fall back to the modeled
/// rule "non-numeric = dimension, numeric = resource".
fn register_fields_from_meta(attributes: &[meta::Attribute]) -> (Vec<AttrDef>, Vec<AttrDef>) {
    let mut dimensions = Vec::new();
    let mut resources = Vec::new();
    for attribute in attributes {
        let def = attr_from_meta(attribute);
        match attribute.role {
            meta::AttributeRole::Dimension => dimensions.push(def),
            meta::AttributeRole::Resource => resources.push(def),
            meta::AttributeRole::Attribute => match attribute.ty {
                meta::TypeDef::Number { .. } => resources.push(def),
                _ => dimensions.push(def),
            },
        }
    }
    (dimensions, resources)
}

/// Flatten register dimensions then resources into `meta` attributes with
/// explicit roles (the original interleaving is not preserved).
fn register_attributes_to_meta(
    dimensions: &[AttrDef],
    resources: &[AttrDef],
) -> Vec<meta::Attribute> {
    dimensions
        .iter()
        .map(|a| attr_to_meta_with_role(a, meta::AttributeRole::Dimension))
        .chain(
            resources
                .iter()
                .map(|a| attr_to_meta_with_role(a, meta::AttributeRole::Resource)),
        )
        .collect()
}

fn tabular_from_meta(section: &meta::TabularSection) -> TabularDef {
    TabularDef {
        name: section.name.clone(),
        synonym: section.synonym.clone(),
        attributes: section.attributes.iter().map(attr_from_meta).collect(),
    }
}

fn tabular_to_meta(section: &TabularDef) -> meta::TabularSection {
    meta::TabularSection {
        name: section.name.clone(),
        synonym: section.synonym.clone(),
        attributes: section.attributes.iter().map(attr_to_meta).collect(),
    }
}

fn form_kind_from_meta(kind: meta::FormKind) -> FormKind {
    match kind {
        meta::FormKind::Item => FormKind::Item,
        meta::FormKind::List => FormKind::List,
        meta::FormKind::Choice => FormKind::Choice,
    }
}

/// Best-effort mapping back to `meta::FormKind`.
///
/// `meta::FormKind` has no "other" variant, so an unknown designer kind is
/// matched by its (localized) name and otherwise falls back to `Item`.
fn form_kind_to_meta(kind: &FormKind) -> meta::FormKind {
    match kind {
        FormKind::Item => meta::FormKind::Item,
        FormKind::List => meta::FormKind::List,
        FormKind::Choice => meta::FormKind::Choice,
        FormKind::Other(name) => {
            let lower = name.to_lowercase();
            if lower.contains("list") || lower.contains("списк") {
                meta::FormKind::List
            } else if lower.contains("choice") || lower.contains("выбор") {
                meta::FormKind::Choice
            } else {
                meta::FormKind::Item
            }
        }
    }
}

/// Maps a decoded layout element kind to the editable model's kind token.
///
/// Only user-level controls are modeled; helper records (context menus,
/// tooltips, search controls, view state) stay layout-only and are preserved
/// untouched when a form layout is rewritten.
pub(crate) fn layout_element_kind_to_model(
    kind: crate::meta::form_layout::FormLayoutElementKind,
) -> Option<&'static str> {
    use crate::meta::form_layout::FormLayoutElementKind as K;
    match kind {
        K::Group => Some("group"),
        K::ButtonGroup => Some("button_group"),
        K::Pages => Some("pages"),
        K::Page => Some("page"),
        K::CommandBar => Some("command_bar"),
        K::Button => Some("button"),
        K::Field => Some("field"),
        K::CheckBox => Some("checkbox"),
        K::Table => Some("table"),
        K::Label => Some("label"),
        K::Decoration => Some("decoration"),
        K::Unknown
        | K::ContextMenu
        | K::SearchString
        | K::ViewState
        | K::SearchControl
        | K::ExtendedTooltip => None,
    }
}

/// Maps a model element kind token to its layout kind and record tag.
pub(crate) fn model_element_kind_to_layout(
    kind: &str,
) -> Option<(crate::meta::form_layout::FormLayoutElementKind, i64)> {
    use crate::meta::form_layout::FormLayoutElementKind as K;
    match kind.trim().to_lowercase().as_str() {
        "field" | "input" => Some((K::Field, 37)),
        "checkbox" => Some((K::CheckBox, 37)),
        "group" => Some((K::Group, 22)),
        "button_group" | "buttongroup" => Some((K::ButtonGroup, 22)),
        "pages" => Some((K::Pages, 22)),
        "page" => Some((K::Page, 22)),
        "command_bar" | "commandbar" => Some((K::CommandBar, 22)),
        "button" => Some((K::Button, 31)),
        "table" => Some((K::Table, 55)),
        "label" => Some((K::Label, 10)),
        "decoration" => Some((K::Decoration, 10)),
        _ => None,
    }
}

/// Whether an element kind stores a data path in the layout record.
pub(crate) fn form_element_kind_supports_data_path(kind: &str) -> bool {
    matches!(
        kind.trim().to_lowercase().as_str(),
        "field" | "input" | "checkbox" | "table"
    )
}

/// Converts one decoded layout element to the editable model representation.
pub(crate) fn layout_element_to_model(
    element: &crate::meta::form_layout::FormLayoutElement,
) -> Option<FormElementDef> {
    let kind = layout_element_kind_to_model(element.kind)?;
    Some(FormElementDef {
        name: element.name.clone(),
        kind: kind.to_string(),
        data_path: element.data_path.clone(),
        title: element.title.clone(),
    })
}

/// Builds a metadata layout from a model form, updating `base` in place where
/// possible: ids, tabular attribute columns, events, geometry, unsupported
/// helper elements and conditional appearance of `base` are preserved.
pub(crate) fn form_def_to_layout(
    form: &FormDef,
    base: Option<&meta::form_layout::FormLayout>,
) -> meta::form_layout::FormLayout {
    use meta::form_layout::{
        FormLayoutAttribute, FormLayoutCommand, FormLayoutElement,
    };
    let mut layout = base.cloned().unwrap_or_default();
    if base.is_none() {
        layout.module = form.module.clone();
        if !form.synonym.is_empty() {
            layout.title = Some(form.synonym.clone());
        }
    }

    let old_attrs = layout.attributes.clone();
    let mut next_attr_id = old_attrs.iter().map(|a| a.id).max().unwrap_or(0).max(0) + 1;
    layout.attributes = form
        .attributes
        .iter()
        .map(|attribute| {
            let existing = old_attrs
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(&attribute.name));
            let id = existing
                .map(|a| a.id)
                .filter(|id| *id > 0)
                .unwrap_or_else(|| {
                    let id = next_attr_id;
                    next_attr_id += 1;
                    id
                });
            FormLayoutAttribute {
                id,
                name: attribute.name.clone(),
                title: if attribute.title.is_empty() {
                    None
                } else {
                    Some(attribute.title.clone())
                },
                ty_hint: attribute.ty_hint.clone(),
                main: attribute.main,
                columns: existing.map(|a| a.columns.clone()).unwrap_or_default(),
            }
        })
        .collect();

    let old_commands = layout.commands.clone();
    let mut next_command_id = old_commands.iter().map(|c| c.id).max().unwrap_or(0).max(0) + 1;
    layout.commands = form
        .commands
        .iter()
        .map(|command| {
            let existing = old_commands
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(&command.name));
            let id = existing
                .map(|c| c.id)
                .filter(|id| *id > 0)
                .unwrap_or_else(|| {
                    let id = next_command_id;
                    next_command_id += 1;
                    id
                });
            FormLayoutCommand {
                id,
                name: command.name.clone(),
                title: command.title.clone(),
                tooltip: existing.and_then(|c| c.tooltip.clone()),
                action: Some(
                    command
                        .action
                        .clone()
                        .unwrap_or_else(|| command.name.clone()),
                ),
                visible: existing.and_then(|c| c.visible),
                enabled: existing.and_then(|c| c.enabled),
            }
        })
        .collect();

    let old_elements = layout.elements.clone();
    let mut wanted: HashMap<String, &FormElementDef> = HashMap::new();
    for element in &form.elements {
        wanted
            .entry(element.name.to_lowercase())
            .or_insert(element);
    }
    let mut used_wanted: HashSet<String> = HashSet::new();
    let mut new_elements: Vec<FormLayoutElement> = Vec::new();
    for old in &old_elements {
        let key = old.name.to_lowercase();
        if let Some(element) = wanted.get(&key).copied().filter(|_| !used_wanted.contains(&key)) {
            used_wanted.insert(key);
            if let Some((kind, tag)) = model_element_kind_to_layout(&element.kind) {
                let data_path = if form_element_kind_supports_data_path(&element.kind) {
                    element.data_path.clone()
                } else {
                    old.data_path.clone()
                };
                new_elements.push(FormLayoutElement {
                    tag,
                    name: element.name.clone(),
                    geometry: old.geometry,
                    parent: old.parent,
                    kind,
                    title: element.title.clone(),
                    data_path,
                    visible: old.visible,
                    enabled: old.enabled,
                    command: old.command.clone(),
                    events: old.events.clone(),
                });
            } else {
                new_elements.push(old.clone());
            }
            continue;
        }
        // Helper/unsupported elements are not part of the model; keep them in
        // place. Supported model elements no longer present are removed.
        if layout_element_kind_to_model(old.kind).is_none() {
            new_elements.push(old.clone());
        }
    }
    let mut next_element_id = 0i64;
    for element in &form.elements {
        let key = element.name.to_lowercase();
        if used_wanted.contains(&key) {
            continue;
        }
        if let Some((kind, tag)) = model_element_kind_to_layout(&element.kind) {
            let data_path = if form_element_kind_supports_data_path(&element.kind) {
                element.data_path.clone()
            } else {
                None
            };
            let _ = &mut next_element_id;
            new_elements.push(FormLayoutElement {
                tag,
                name: element.name.clone(),
                geometry: None,
                parent: None,
                kind,
                title: element.title.clone(),
                data_path,
                visible: None,
                enabled: None,
                command: None,
                events: Vec::new(),
            });
        }
    }
    layout.elements = new_elements;
    layout
}

pub(crate) fn form_from_meta(form: &meta::FormMeta) -> FormDef {
    let mut attributes = Vec::new();
    let mut commands = Vec::new();
    let mut elements: Vec<FormElementDef> = Vec::new();
    if let Some(layout) = &form.layout {
        attributes = layout
            .attributes
            .iter()
            .map(|attribute| FormAttrDef {
                name: attribute.name.clone(),
                title: attribute.title.clone().unwrap_or_default(),
                ty_hint: attribute.ty_hint.clone(),
                main: attribute.main,
            })
            .collect();
        commands = layout
            .commands
            .iter()
            .map(|command| FormCommandDef {
                name: command.name.clone(),
                title: command.title.clone(),
                action: command.action.clone(),
            })
            .collect();
        for element in &layout.elements {
            if let Some(model_element) = layout_element_to_model(element) {
                if elements
                    .iter()
                    .any(|existing: &FormElementDef| existing.name.eq_ignore_ascii_case(&model_element.name))
                {
                    continue;
                }
                elements.push(model_element);
            }
        }
    }
    FormDef {
        name: form.name.clone(),
        synonym: String::new(),
        kind: form_kind_from_meta(form.kind),
        module: form.module.clone(),
        attributes,
        commands,
        elements,
    }
}

/// Merge model forms with their original metadata: unchanged imported forms
/// keep their full layout/events/module, edited modules update both the form
/// and its parsed layout module, new forms convert from the model.
fn merge_forms(
    source: Option<&meta::MetadataObject>,
    forms: &[FormDef],
) -> Vec<meta::FormMeta> {
    forms
        .iter()
        .map(|form| {
            if let Some(original) = source.and_then(|s| {
                s.forms
                    .iter()
                    .find(|f| f.name.eq_ignore_ascii_case(&form.name))
            }) {
                let baseline = form_from_meta(original);
                let module_changed =
                    !form.module.is_empty() && form.module != original.module;
                let layout_changed = form.attributes != baseline.attributes
                    || form.commands != baseline.commands
                    || form.elements != baseline.elements;
                let kind = form_kind_to_meta(&form.kind);
                let kind_changed = merged_kind_changed(original.kind, kind);
                if !module_changed && !layout_changed && !kind_changed {
                    return original.clone();
                }
                let mut merged = original.clone();
                if kind_changed {
                    merged.kind = kind;
                }
                if module_changed {
                    merged.module = form.module.clone();
                }
                if layout_changed {
                    let mut layout = form_def_to_layout(form, original.layout.as_ref());
                    if module_changed {
                        layout.module = form.module.clone();
                    } else if original.layout.is_none() && layout.module.is_empty() {
                        layout.module = original.module.clone();
                    }
                    merged.layout = Some(layout);
                } else if module_changed {
                    if let Some(layout) = &mut merged.layout {
                        layout.module = form.module.clone();
                    }
                }
                merged
            } else {
                form_to_meta(form)
            }
        })
        .collect()
}

fn merged_kind_changed(original: meta::FormKind, wanted: meta::FormKind) -> bool {
    original != wanted
}

fn form_to_meta(form: &FormDef) -> meta::FormMeta {
    let has_layout = !form.attributes.is_empty()
        || !form.commands.is_empty()
        || !form.elements.is_empty();
    let layout = if has_layout {
        Some(form_def_to_layout(form, None))
    } else {
        None
    };
    meta::FormMeta {
        name: form.name.clone(),
        kind: form_kind_to_meta(&form.kind),
        module: form.module.clone(),
        layout,
    }
}

// ---------------------------------------------------------------------------
// Text format
// ---------------------------------------------------------------------------

/// Header of the designer text format.
pub const FORMAT_HEADER: &str = "remove1c-config 1";

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

fn line_error(line: usize, message: impl fmt::Display) -> String {
    format!("line {}: {}", line, message)
}

fn unescape(text: &str, line: usize) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(other) => {
                return Err(line_error(line, format!("invalid escape '\\{}'", other)));
            }
            None => return Err(line_error(line, "trailing backslash")),
        }
    }
    Ok(out)
}

fn write_attr(out: &mut String, indent: &str, attr: &AttrDef) {
    write_named_attr(out, indent, "attribute", attr);
}

/// Write an attribute-like block with `keyword` (`attribute`, `dimension` or
/// `resource`) as the opening line.
fn write_named_attr(out: &mut String, indent: &str, keyword: &str, attr: &AttrDef) {
    out.push_str(&format!("{indent}{keyword} {}\n", escape(&attr.name)));
    out.push_str(&format!("{indent}  synonym {}\n", escape(&attr.synonym)));
    out.push_str(&format!("{indent}  type {}\n", type_to_text(&attr.ty)));
    out.push_str(&format!("{indent}  required {}\n", attr.required));
}

fn acc_kind_to_text(kind: AccKind) -> &'static str {
    match kind {
        AccKind::Balances => "balances",
        AccKind::Turnovers => "turnovers",
    }
}

fn acc_kind_from_text(text: &str, line: usize) -> Result<AccKind, String> {
    match text {
        "balances" => Ok(AccKind::Balances),
        "turnovers" => Ok(AccKind::Turnovers),
        _ => Err(line_error(
            line,
            format!("unknown accumulation register kind '{}'", text),
        )),
    }
}

fn number_periodicity_to_text(periodicity: NumberPeriodicity) -> &'static str {
    match periodicity {
        NumberPeriodicity::NonPeriodic => "none",
        NumberPeriodicity::Year => "year",
        NumberPeriodicity::Quarter => "quarter",
        NumberPeriodicity::Month => "month",
        NumberPeriodicity::Day => "day",
    }
}

fn number_periodicity_from_text(text: &str, line: usize) -> Result<NumberPeriodicity, String> {
    match text {
        "none" => Ok(NumberPeriodicity::NonPeriodic),
        "year" => Ok(NumberPeriodicity::Year),
        "quarter" => Ok(NumberPeriodicity::Quarter),
        "month" => Ok(NumberPeriodicity::Month),
        "day" => Ok(NumberPeriodicity::Day),
        _ => Err(line_error(
            line,
            format!("unknown number periodicity '{}'", text),
        )),
    }
}

fn parse_number_length(value: &str, line: usize) -> Result<usize, String> {
    let length = value
        .parse::<usize>()
        .map_err(|_| line_error(line, format!("invalid length '{}'", value)))?;
    if length > MAX_NUMBER_LENGTH {
        return Err(line_error(
            line,
            format!("length {} exceeds the maximum {}", length, MAX_NUMBER_LENGTH),
        ));
    }
    Ok(length)
}

fn write_accumulation_register(out: &mut String, register: &AccumulationRegisterDef) {
    out.push_str(&format!(
        "accumulation_register {}\n",
        escape(&register.name)
    ));
    out.push_str(&format!("  synonym {}\n", escape(&register.synonym)));
    out.push_str(&format!("  kind {}\n", acc_kind_to_text(register.kind)));
    for dimension in &register.dimensions {
        write_named_attr(out, "  ", "dimension", dimension);
    }
    for resource in &register.resources {
        write_named_attr(out, "  ", "resource", resource);
    }
}

fn write_information_register(out: &mut String, register: &InformationRegisterDef) {
    out.push_str(&format!(
        "information_register {}\n",
        escape(&register.name)
    ));
    out.push_str(&format!("  synonym {}\n", escape(&register.synonym)));
    out.push_str(&format!("  periodic {}\n", register.periodic));
    for dimension in &register.dimensions {
        write_named_attr(out, "  ", "dimension", dimension);
    }
    for resource in &register.resources {
        write_named_attr(out, "  ", "resource", resource);
    }
}

fn write_posting_rule(out: &mut String, rule: &PostingRuleDef) {
    out.push_str(&format!(
        "posting_rule {} {} {}\n",
        escape(&rule.document),
        escape(&rule.tabular_section),
        escape(&rule.register)
    ));
    for (register_attr, document_attr) in &rule.dim_map {
        out.push_str(&format!(
            "  dim_map {} {}\n",
            escape(register_attr),
            escape(document_attr)
        ));
    }
    for (register_attr, document_attr) in &rule.resource_map {
        out.push_str(&format!(
            "  resource_map {} {}\n",
            escape(register_attr),
            escape(document_attr)
        ));
    }
}

fn write_tabular(out: &mut String, indent: &str, section: &TabularDef) {
    out.push_str(&format!("{indent}tabular {}\n", escape(&section.name)));
    out.push_str(&format!("{indent}  synonym {}\n", escape(&section.synonym)));
    for attribute in &section.attributes {
        write_attr(out, &format!("{indent}  "), attribute);
    }
}

fn write_module(out: &mut String, indent: &str, module: &str) {
    if !module.is_empty() {
        out.push_str(&format!("{indent}module {}\n", escape(module)));
    }
}

fn write_form(out: &mut String, indent: &str, form: &FormDef) {
    out.push_str(&format!("{indent}form {}\n", escape(&form.name)));
    out.push_str(&format!("{indent}  synonym {}\n", escape(&form.synonym)));
    out.push_str(&format!(
        "{indent}  kind {}\n",
        form_kind_to_text(&form.kind)
    ));
    write_module(out, &format!("{indent}  "), &form.module);
    for attribute in &form.attributes {
        out.push_str(&format!(
            "{indent}  form_attribute {}\n",
            escape(&attribute.name)
        ));
        out.push_str(&format!("{indent}    title {}\n", escape(&attribute.title)));
        if let Some(ty_hint) = &attribute.ty_hint {
            out.push_str(&format!("{indent}    type_hint {}\n", escape(ty_hint)));
        }
        if attribute.main {
            out.push_str(&format!("{indent}    main true\n"));
        }
    }
    for command in &form.commands {
        out.push_str(&format!(
            "{indent}  form_command {}\n",
            escape(&command.name)
        ));
        out.push_str(&format!("{indent}    title {}\n", escape(&command.title)));
        if let Some(action) = &command.action {
            out.push_str(&format!("{indent}    action {}\n", escape(action)));
        }
    }
    for element in &form.elements {
        out.push_str(&format!("{indent}  element {}\n", escape(&element.name)));
        out.push_str(&format!("{indent}    kind {}\n", escape(&element.kind)));
        if let Some(data_path) = &element.data_path {
            out.push_str(&format!("{indent}    data_path {}\n", escape(data_path)));
        }
        if let Some(title) = &element.title {
            out.push_str(&format!("{indent}    title {}\n", escape(title)));
        }
    }
}

fn form_kind_to_text(kind: &FormKind) -> String {
    match kind {
        FormKind::Item => "item".to_string(),
        FormKind::List => "list".to_string(),
        FormKind::Choice => "choice".to_string(),
        FormKind::Other(name) => format!("other {}", escape(name)),
    }
}

fn form_kind_from_text(text: &str, line: usize) -> Result<FormKind, String> {
    match text {
        "item" => Ok(FormKind::Item),
        "list" => Ok(FormKind::List),
        "choice" => Ok(FormKind::Choice),
        _ => match text.strip_prefix("other ") {
            Some(name) => Ok(FormKind::Other(unescape(name, line)?)),
            None => Err(line_error(line, format!("unknown form kind '{}'", text))),
        },
    }
}

fn type_to_text(ty: &TypeDef) -> String {
    match ty {
        TypeDef::String => "string".to_string(),
        TypeDef::Number { precision, scale } => format!("number {precision} {scale}"),
        TypeDef::Date => "date".to_string(),
        TypeDef::Bool => "bool".to_string(),
        TypeDef::Ref { to } => format!("ref {}", escape(to)),
        TypeDef::Any => "any".to_string(),
    }
}

fn type_from_text(text: &str, line: usize) -> Result<TypeDef, String> {
    match text {
        "string" => Ok(TypeDef::String),
        "date" => Ok(TypeDef::Date),
        "bool" => Ok(TypeDef::Bool),
        "any" => Ok(TypeDef::Any),
        _ => {
            if let Some(rest) = text.strip_prefix("number ") {
                let mut parts = rest.split_whitespace();
                let precision = parts
                    .next()
                    .ok_or_else(|| line_error(line, "number needs precision and scale"))?
                    .parse::<u32>()
                    .map_err(|_| line_error(line, "invalid number precision"))?;
                let scale = parts
                    .next()
                    .ok_or_else(|| line_error(line, "number needs precision and scale"))?
                    .parse::<u32>()
                    .map_err(|_| line_error(line, "invalid number scale"))?;
                if parts.next().is_some() {
                    return Err(line_error(
                        line,
                        "number takes exactly precision and scale",
                    ));
                }
                Ok(TypeDef::Number { precision, scale })
            } else if let Some(rest) = text.strip_prefix("ref ") {
                let target = unescape(rest, line)?;
                if target.is_empty() {
                    return Err(line_error(line, "ref needs an object name"));
                }
                Ok(TypeDef::Ref { to: target })
            } else {
                Err(line_error(line, format!("unknown type '{}'", text)))
            }
        }
    }
}

fn parse_bool(text: &str, line: usize) -> Result<bool, String> {
    match text {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(line_error(
            line,
            format!("expected true or false, got '{}'", text),
        )),
    }
}

fn parse_name(text: &str, line: usize, kind: &str) -> Result<String, String> {
    let name = unescape(text, line)?;
    if name.trim().is_empty() {
        return Err(line_error(line, format!("{} name must not be empty", kind)));
    }
    Ok(name)
}

fn parse_unique<'a>(
    names: impl Iterator<Item = &'a str>,
    name: &str,
    kind: &str,
    line: usize,
) -> Result<(), String> {
    if names.into_iter().any(|existing| existing == name) {
        Err(line_error(
            line,
            format!("duplicate {} name '{}'", kind, name),
        ))
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Ctx {
    Root,
    Object {
        catalog: bool,
        object: usize,
    },
    ObjectAttr {
        catalog: bool,
        object: usize,
        attr: usize,
    },
    Tabular {
        catalog: bool,
        object: usize,
        section: usize,
    },
    TabularAttr {
        catalog: bool,
        object: usize,
        section: usize,
        attr: usize,
    },
    Form {
        catalog: bool,
        object: usize,
        form: usize,
    },
    FormElement {
        catalog: bool,
        object: usize,
        form: usize,
        element: usize,
    },
    FormAttr {
        catalog: bool,
        object: usize,
        form: usize,
        attr: usize,
    },
    FormCommand {
        catalog: bool,
        object: usize,
        form: usize,
        command: usize,
    },
    AccumulationRegister {
        register: usize,
    },
    AccumulationField {
        register: usize,
        field: usize,
        resource: bool,
    },
    InformationRegister {
        register: usize,
    },
    InformationField {
        register: usize,
        field: usize,
        resource: bool,
    },
    PostingRule {
        rule: usize,
    },
    Role {
        role: usize,
    },
    User {
        user: usize,
    },
    CommonModule {
        module: usize,
    },
}

impl Ctx {
    /// The object the current line belongs to, if any.
    fn current_object(&self) -> Option<(bool, usize)> {
        match *self {
            Ctx::Object { catalog, object }
            | Ctx::ObjectAttr { catalog, object, .. }
            | Ctx::Tabular { catalog, object, .. }
            | Ctx::TabularAttr { catalog, object, .. }
            | Ctx::Form { catalog, object, .. }
            | Ctx::FormElement { catalog, object, .. }
            | Ctx::FormAttr { catalog, object, .. }
            | Ctx::FormCommand { catalog, object, .. } => Some((catalog, object)),
            Ctx::Root
            | Ctx::AccumulationRegister { .. }
            | Ctx::AccumulationField { .. }
            | Ctx::InformationRegister { .. }
            | Ctx::InformationField { .. }
            | Ctx::PostingRule { .. }
            | Ctx::Role { .. }
            | Ctx::User { .. }
            | Ctx::CommonModule { .. } => None,
        }
    }

    /// The tabular section the current line belongs to, if any.
    fn current_section(&self) -> Option<(bool, usize, usize)> {
        match *self {
            Ctx::Tabular {
                catalog,
                object,
                section,
            }
            | Ctx::TabularAttr {
                catalog,
                object,
                section,
                ..
            } => Some((catalog, object, section)),
            _ => None,
        }
    }

    /// The form the current line belongs to, if any.
    fn current_form(&self) -> Option<(bool, usize, usize)> {
        match *self {
            Ctx::Form {
                catalog,
                object,
                form,
            }
            | Ctx::FormElement {
                catalog,
                object,
                form,
                ..
            }
            | Ctx::FormAttr {
                catalog,
                object,
                form,
                ..
            }
            | Ctx::FormCommand {
                catalog,
                object,
                form,
                ..
            } => Some((catalog, object, form)),
            _ => None,
        }
    }

    /// The register the current line belongs to: `(accumulation, index)`.
    fn current_register(&self) -> Option<(bool, usize)> {
        match *self {
            Ctx::AccumulationRegister { register }
            | Ctx::AccumulationField { register, .. } => Some((true, register)),
            Ctx::InformationRegister { register } | Ctx::InformationField { register, .. } => {
                Some((false, register))
            }
            _ => None,
        }
    }

}

struct Parser {
    model: ConfigModel,
    ctx: Ctx,
    header_seen: bool,
}

impl Parser {
    fn new() -> Self {
        Parser {
            model: ConfigModel::default(),
            ctx: Ctx::Root,
            header_seen: false,
        }
    }

    fn finish(self) -> Result<ConfigModel, String> {
        if !self.header_seen {
            return Err(line_error(1, format!("expected header '{}'", FORMAT_HEADER)));
        }
        Ok(self.model)
    }

    fn line(&mut self, line: usize, raw: &str) -> Result<(), String> {
        let indented = raw.starts_with([' ', '\t']);
        let trimmed = raw.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return Ok(());
        }
        if !self.header_seen {
            if trimmed.trim_end() != FORMAT_HEADER {
                return Err(line_error(
                    line,
                    format!("expected header '{}'", FORMAT_HEADER),
                ));
            }
            self.header_seen = true;
            return Ok(());
        }

        let (keyword, value) = match trimmed.find(' ') {
            Some(pos) => (&trimmed[..pos], &trimmed[pos + 1..]),
            None => (trimmed, ""),
        };

        match keyword {
            "name" => {
                if !self.model.catalogs.is_empty()
                    || !self.model.documents.is_empty()
                    || !self.model.accumulation_registers.is_empty()
                    || !self.model.information_registers.is_empty()
                    || !self.model.roles.is_empty()
                    || !self.model.users.is_empty()
                {
                    return Err(line_error(line, "'name' must appear before objects"));
                }
                self.model.name = unescape(value, line)?;
            }
            "synonym" => self.set_synonym(value, line)?,
            "role" => self.parse_role_line(value, line, indented)?,
            "user" => self.push_user(value, line)?,
            "common_module" => self.push_common_module(value, line)?,
            "server" => self.set_common_flag(value, line, 0)?,
            "server_call" => self.set_common_flag(value, line, 1)?,
            "external_connection" => self.set_common_flag(value, line, 2)?,
            "privileged" => self.set_common_flag(value, line, 3)?,
            "client" => self.set_common_flag(value, line, 5)?,
            "return_values_reuse" => self.set_common_return_values_reuse(value, line)?,
            "grant" => self.push_role_grant(value, line)?,
            "restriction" => self.push_role_restriction(value, line)?,
            "global" => match self.ctx {
                Ctx::CommonModule { .. } => self.set_common_flag(value, line, 4)?,
                _ => self.push_role_global(value, line)?,
            },
            "full_name" => self.set_full_name(value, line)?,
            "disabled" => self.set_disabled(value, line)?,
            "password_hash" => self.set_user_password_field(value, line, 0)?,
            "password_salt" => self.set_user_password_field(value, line, 1)?,
            "password_iterations" => self.set_user_password_field(value, line, 2)?,
            "source" => {
                let source = PreservedObject::from_raw_line(value.trim(), line)?;
                self.model.source_objects.push(source);
                self.ctx = Ctx::Root;
            }
            "preserved" => {
                let preserved = PreservedObject::from_raw_line(value.trim(), line)?;
                self.model.preserved_objects.push(preserved);
                self.ctx = Ctx::Root;
            }
            "catalog" => self.push_object(value, line, true)?,
            "document" => self.push_object(value, line, false)?,
            "accumulation_register" => self.push_register(value, line, true)?,
            "information_register" => self.push_register(value, line, false)?,
            "dimension" => self.push_register_field(value, line, false)?,
            "resource" => self.push_register_field(value, line, true)?,
            "posting_rule" => self.push_posting_rule(value, line)?,
            "dim_map" => self.push_posting_rule_map(value, line, false)?,
            "resource_map" => self.push_posting_rule_map(value, line, true)?,
            "periodic" => self.set_periodic(value, line)?,
            "posting" => self.set_posting(value, line)?,
            "number_length" => self.set_number_length(value, line)?,
            "number_auto" => self.set_number_auto(value, line)?,
            "number_periodicity" => self.set_number_periodicity(value, line)?,
            "code_length" => self.set_code_length(value, line)?,
            "module" => self.set_module(value, line)?,
            "attribute" => self.push_attribute(value, line)?,
            "tabular" => self.push_tabular(value, line)?,
            "form" => self.push_form(value, line)?,
            "form_attribute" => self.push_form_attribute(value, line)?,
            "form_command" => self.push_form_command(value, line)?,
            "element" => self.push_element(value, line)?,
            "kind" => self.set_kind(value, line)?,
            "data_path" => self.set_data_path(value, line)?,
            "title" => self.set_title(value, line)?,
            "type_hint" => self.set_type_hint(value, line)?,
            "main" => self.set_form_attr_main(value, line)?,
            "action" => self.set_form_command_action(value, line)?,
            "type" => self.set_type(value, line)?,
            "required" => self.set_required(value, line)?,
            other => {
                return Err(line_error(line, format!("unknown keyword '{}'", other)));
            }
        }
        Ok(())
    }

    fn set_synonym(&mut self, value: &str, line: usize) -> Result<(), String> {
        let synonym = unescape(value, line)?;
        match self.ctx {
            Ctx::Root => self.model.synonym = synonym,
            Ctx::Object { catalog, object } => {
                *object_at(&mut self.model, catalog, object).synonym_mut() = synonym;
            }
            Ctx::ObjectAttr {
                catalog,
                object,
                attr,
            } => attr_at(&mut self.model, catalog, object, None, attr).synonym = synonym,
            Ctx::Tabular {
                catalog,
                object,
                section,
            } => {
                tabular_at(&mut self.model, catalog, object, section).synonym = synonym;
            }
            Ctx::TabularAttr {
                catalog,
                object,
                section,
                attr,
            } => {
                attr_at(&mut self.model, catalog, object, Some(section), attr).synonym = synonym;
            }
            Ctx::Form {
                catalog,
                object,
                form,
            } => form_at(&mut self.model, catalog, object, form).synonym = synonym,
            Ctx::FormElement { .. } => {
                return Err(line_error(
                    line,
                    "'synonym' is not allowed inside a form element",
                ));
            }
            Ctx::FormAttr { .. } | Ctx::FormCommand { .. } => {
                return Err(line_error(
                    line,
                    "'synonym' is not allowed inside a form attribute or command",
                ));
            }
            Ctx::AccumulationRegister { register } => {
                self.model.accumulation_registers[register].synonym = synonym;
            }
            Ctx::InformationRegister { register } => {
                self.model.information_registers[register].synonym = synonym;
            }
            Ctx::AccumulationField {
                register,
                field,
                resource,
            } => {
                register_field_at(&mut self.model, true, register, field, resource).synonym =
                    synonym;
            }
            Ctx::InformationField {
                register,
                field,
                resource,
            } => {
                register_field_at(&mut self.model, false, register, field, resource).synonym =
                    synonym;
            }
            Ctx::PostingRule { .. } => {
                return Err(line_error(
                    line,
                    "'synonym' is not allowed inside a posting rule",
                ));
            }
            Ctx::Role { .. } => {
                return Err(line_error(line, "'synonym' is not allowed inside a role"));
            }
            Ctx::User { .. } => {
                return Err(line_error(line, "'synonym' is not allowed inside a user"));
            }
            Ctx::CommonModule { module } => {
                self.model.common_modules[module].synonym = synonym;
            }
        }
        Ok(())
    }

    fn parse_role_line(&mut self, value: &str, line: usize, indented: bool) -> Result<(), String> {
        if let Ctx::User { user } = self.ctx {
            let role = parse_name(value, line, "role")?;
            let known = self
                .model
                .roles
                .iter()
                .find(|r| r.name.to_lowercase() == role.to_lowercase())
                .map(|r| r.name.clone());
            // Inside a user block an indented `role` line (or a reference to
            // an existing role) assigns a role; an unindented unknown name
            // opens a new root role block (indentation is otherwise cosmetic).
            if indented || known.is_some() {
                let canonical = known.unwrap_or(role);
                let target = &mut self.model.users[user];
                if !target
                    .roles
                    .iter()
                    .any(|existing| existing.to_lowercase() == canonical.to_lowercase())
                {
                    target.roles.push(canonical);
                }
                return Ok(());
            }
        }
        let name = parse_name(value, line, "role")?;
        let lower = name.to_lowercase();
        if self
            .model
            .roles
            .iter()
            .any(|r| r.name.to_lowercase() == lower)
        {
            return Err(line_error(line, format!("duplicate role name '{}'", name)));
        }
        let mut role = RoleDef::new(name.clone());
        if rights::is_admin_role_name(&role.name) {
            role.grant_global(Right::Administration);
        }
        self.model.roles.push(role);
        self.ctx = Ctx::Role {
            role: self.model.roles.len() - 1,
        };
        Ok(())
    }

    fn push_user(&mut self, value: &str, line: usize) -> Result<(), String> {
        let name = parse_name(value, line, "user")?;
        let lower = name.to_lowercase();
        if self
            .model
            .users
            .iter()
            .any(|u| u.name.to_lowercase() == lower)
        {
            return Err(line_error(line, format!("duplicate user name '{}'", name)));
        }
        self.model.users.push(UserDef::new(name));
        self.ctx = Ctx::User {
            user: self.model.users.len() - 1,
        };
        Ok(())
    }

    fn push_common_module(&mut self, value: &str, line: usize) -> Result<(), String> {
        let name = parse_name(value, line, "common module")?;
        let lower = name.to_lowercase();
        if self
            .model
            .common_modules
            .iter()
            .any(|m| m.name.to_lowercase() == lower)
        {
            return Err(line_error(
                line,
                format!("duplicate common module name '{}'", name),
            ));
        }
        self.model.common_modules.push(meta::CommonModule {
            name,
            ..Default::default()
        });
        self.ctx = Ctx::CommonModule {
            module: self.model.common_modules.len() - 1,
        };
        Ok(())
    }

    fn set_common_flag(&mut self, value: &str, line: usize, flag: usize) -> Result<(), String> {
        let flag_value = parse_bool(value, line)?;
        let Ctx::CommonModule { module } = self.ctx else {
            return Err(line_error(line, "common module flag is only allowed inside a common module"));
        };
        let target = &mut self.model.common_modules[module];
        match flag {
            0 => target.server = flag_value,
            1 => target.server_call = flag_value,
            2 => target.external_connection = flag_value,
            3 => target.privileged = flag_value,
            4 => target.global = flag_value,
            5 => target.client = flag_value,
            _ => {}
        }
        Ok(())
    }

    fn set_common_return_values_reuse(&mut self, value: &str, line: usize) -> Result<(), String> {
        let Ctx::CommonModule { module } = self.ctx else {
            return Err(line_error(
                line,
                "'return_values_reuse' is only allowed inside a common module",
            ));
        };
        let mode: u8 = value.trim().parse().map_err(|_| {
            line_error(
                line,
                format!("invalid return_values_reuse mode '{}'", value.trim()),
            )
        })?;
        if mode > 2 {
            return Err(line_error(
                line,
                format!("invalid return_values_reuse mode '{}'", value.trim()),
            ));
        }
        self.model.common_modules[module].return_values_reuse = mode;
        Ok(())
    }

    fn push_role_grant(&mut self, value: &str, line: usize) -> Result<(), String> {
        let Ctx::Role { role } = self.ctx else {
            return Err(line_error(line, "'grant' is only allowed inside a role"));
        };
        let text = value.trim();
        let Some(pos) = text.rfind(char::is_whitespace) else {
            return Err(line_error(line, "grant takes an object name and a right"));
        };
        let object_text = text[..pos].trim_end();
        let right_text = text[pos..].trim();
        let right = Right::parse(right_text)
            .ok_or_else(|| line_error(line, format!("unknown right '{}'", right_text)))?;
        let object = parse_name(object_text, line, "role object")?;
        self.model.roles[role].grant_object(object, right);
        Ok(())
    }

    fn push_role_global(&mut self, value: &str, line: usize) -> Result<(), String> {
        let Ctx::Role { role } = self.ctx else {
            return Err(line_error(line, "'global' is only allowed inside a role"));
        };
        let right = Right::parse(value.trim())
            .ok_or_else(|| line_error(line, format!("unknown right '{}'", value.trim())))?;
        self.model.roles[role].grant_global(right);
        Ok(())
    }

    fn push_role_restriction(&mut self, value: &str, line: usize) -> Result<(), String> {
        let Ctx::Role { role } = self.ctx else {
            return Err(line_error(
                line,
                "'restriction' is only allowed inside a role",
            ));
        };
        let (object_text, expression_text) = if let Some((object, expression)) = value.split_once('\t') {
            (object, expression)
        } else if let Some((object, expression)) = value.trim().split_once(' ') {
            (object, expression)
        } else {
            return Err(line_error(
                line,
                "restriction takes an object name and an expression",
            ));
        };
        let object = parse_name(object_text.trim(), line, "restriction object")?;
        let expression = unescape(expression_text.trim(), line)?;
        if let Err(message) = rights::CompiledRestriction::parse(&expression) {
            return Err(line_error(line, format!("invalid row restriction: {}", message)));
        }
        self.model.roles[role]
            .set_restriction(&object, [expression])
            .map_err(|e| line_error(line, e.to_string()))?;
        Ok(())
    }

    fn set_full_name(&mut self, value: &str, line: usize) -> Result<(), String> {
        let Ctx::User { user } = self.ctx else {
            return Err(line_error(
                line,
                "'full_name' is only allowed inside a user",
            ));
        };
        let full_name = unescape(value, line)?;
        self.model.users[user].full_name = full_name;
        Ok(())
    }

    fn set_disabled(&mut self, value: &str, line: usize) -> Result<(), String> {
        let Ctx::User { user } = self.ctx else {
            return Err(line_error(
                line,
                "'disabled' is only allowed inside a user",
            ));
        };
        let disabled = parse_bool(value.trim(), line)?;
        self.model.users[user].disabled = disabled;
        Ok(())
    }

    fn set_user_password_field(&mut self, value: &str, line: usize, field: usize) -> Result<(), String> {
        let Ctx::User { user } = self.ctx else {
            return Err(line_error(
                line,
                "password fields are only allowed inside a user",
            ));
        };
        let text = value.trim();
        let target = &mut self.model.users[user];
        match field {
            0 => {
                if text.is_empty()
                    || text.len() % 2 != 0
                    || !text.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(line_error(
                        line,
                        format!("invalid password hash '{}'", text),
                    ));
                }
                target.password_hash = text.to_ascii_lowercase();
            }
            1 => {
                if text.is_empty()
                    || text.len() % 2 != 0
                    || !text.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(line_error(line, format!("invalid password salt '{}'", text)));
                }
                target.password_salt = text.to_ascii_lowercase();
            }
            _ => {
                let iterations: u32 = text.parse().map_err(|_| {
                    line_error(line, format!("invalid password_iterations '{}'", text))
                })?;
                if iterations == 0 {
                    return Err(line_error(line, "password_iterations must be positive"));
                }
                target.password_iterations = iterations;
            }
        }
        Ok(())
    }

    fn push_object(&mut self, value: &str, line: usize, catalog: bool) -> Result<(), String> {
        let kind = if catalog { "catalog" } else { "document" };
        let name = parse_name(value, line, kind)?;
        let object = if catalog {
            parse_unique(self.model.catalogs.iter().map(|c| c.name.as_str()), &name, kind, line)?;
            self.model.catalogs.push(CatalogDef {
                name,
                synonym: String::new(),
                module: String::new(),
                attributes: Vec::new(),
                tabular_sections: Vec::new(),
                forms: Vec::new(),
                code_length: 0,
            });
            self.model.catalogs.len() - 1
        } else {
            parse_unique(
                self.model.documents.iter().map(|d| d.name.as_str()),
                &name,
                kind,
                line,
            )?;
            self.model.documents.push(DocumentDef {
                name,
                synonym: String::new(),
                module: String::new(),
                attributes: Vec::new(),
                tabular_sections: Vec::new(),
                forms: Vec::new(),
                posting: false,
                number_length: 0,
                number_auto: false,
                number_periodicity: NumberPeriodicity::NonPeriodic,
            });
            self.model.documents.len() - 1
        };
        self.ctx = Ctx::Object { catalog, object };
        Ok(())
    }

    fn push_register(&mut self, value: &str, line: usize, accumulation: bool) -> Result<(), String> {
        let kind = if accumulation {
            "accumulation register"
        } else {
            "information register"
        };
        let name = parse_name(value, line, kind)?;
        if accumulation {
            parse_unique(
                self.model.accumulation_registers.iter().map(|r| r.name.as_str()),
                &name,
                kind,
                line,
            )?;
            self.model.accumulation_registers.push(
                AccumulationRegisterDef::new(name, "", AccKind::Balances),
            );
            self.ctx = Ctx::AccumulationRegister {
                register: self.model.accumulation_registers.len() - 1,
            };
        } else {
            parse_unique(
                self.model.information_registers.iter().map(|r| r.name.as_str()),
                &name,
                kind,
                line,
            )?;
            self.model
                .information_registers
                .push(InformationRegisterDef::new(name, "", false));
            self.ctx = Ctx::InformationRegister {
                register: self.model.information_registers.len() - 1,
            };
        }
        Ok(())
    }

    fn push_register_field(
        &mut self,
        value: &str,
        line: usize,
        resource: bool,
    ) -> Result<(), String> {
        let kind = register_field_kind(resource);
        let name = parse_name(value, line, kind)?;
        match self.ctx.current_register() {
            Some((true, register)) => {
                let reg = &mut self.model.accumulation_registers[register];
                parse_unique(
                    reg.dimensions
                        .iter()
                        .chain(reg.resources.iter())
                        .map(|a| a.name.as_str()),
                    &name,
                    kind,
                    line,
                )?;
                let field = if resource {
                    reg.resources.push(AttrDef::new(name, "", TypeDef::String));
                    reg.resources.len() - 1
                } else {
                    reg.dimensions.push(AttrDef::new(name, "", TypeDef::String));
                    reg.dimensions.len() - 1
                };
                self.ctx = Ctx::AccumulationField {
                    register,
                    field,
                    resource,
                };
            }
            Some((false, register)) => {
                let reg = &mut self.model.information_registers[register];
                parse_unique(
                    reg.dimensions
                        .iter()
                        .chain(reg.resources.iter())
                        .map(|a| a.name.as_str()),
                    &name,
                    kind,
                    line,
                )?;
                let field = if resource {
                    reg.resources.push(AttrDef::new(name, "", TypeDef::String));
                    reg.resources.len() - 1
                } else {
                    reg.dimensions.push(AttrDef::new(name, "", TypeDef::String));
                    reg.dimensions.len() - 1
                };
                self.ctx = Ctx::InformationField {
                    register,
                    field,
                    resource,
                };
            }
            None => {
                return Err(line_error(
                    line,
                    format!("'{}' is only allowed inside a register", kind),
                ));
            }
        }
        Ok(())
    }

    fn push_posting_rule(&mut self, value: &str, line: usize) -> Result<(), String> {
        let parts: Vec<&str> = value.split_whitespace().collect();
        if parts.len() != 3 {
            return Err(line_error(
                line,
                "posting_rule takes document, tabular section and register names",
            ));
        }
        let document = parse_name(parts[0], line, "document")?;
        let tabular_section = parse_name(parts[1], line, "tabular section")?;
        let register = parse_name(parts[2], line, "accumulation register")?;
        let key = format!("{}.{}.{}", document, tabular_section, register);
        parse_unique(
            self.model
                .posting_rules
                .iter()
                .map(|r| r.key())
                .collect::<Vec<_>>()
                .iter()
                .map(|s| s.as_str()),
            &key,
            "posting rule",
            line,
        )?;
        self.model
            .posting_rules
            .push(PostingRuleDef::new(document, tabular_section, register));
        let rule = self.model.posting_rules.len() - 1;
        self.ctx = Ctx::PostingRule { rule };
        Ok(())
    }

    fn push_posting_rule_map(
        &mut self,
        value: &str,
        line: usize,
        resource: bool,
    ) -> Result<(), String> {
        let Ctx::PostingRule { rule } = self.ctx else {
            return Err(line_error(
                line,
                format!(
                    "'{}' is only allowed inside a posting rule",
                    if resource { "resource_map" } else { "dim_map" }
                ),
            ));
        };
        let parts: Vec<&str> = value.split_whitespace().collect();
        if parts.len() != 2 {
            return Err(line_error(
                line,
                format!(
                    "{} takes register attribute and document attribute names",
                    if resource { "resource_map" } else { "dim_map" }
                ),
            ));
        }
        let pair = (
            parse_name(parts[0], line, "register attribute")?,
            parse_name(parts[1], line, "document attribute")?,
        );
        let rule = &mut self.model.posting_rules[rule];
        if resource {
            rule.resource_map.push(pair);
        } else {
            rule.dim_map.push(pair);
        }
        Ok(())
    }

    fn set_periodic(&mut self, value: &str, line: usize) -> Result<(), String> {
        let periodic = parse_bool(value, line)?;
        match self.ctx {
            Ctx::InformationRegister { register } => {
                self.model.information_registers[register].periodic = periodic;
                Ok(())
            }
            _ => Err(line_error(
                line,
                "'periodic' is only allowed inside an information register",
            )),
        }
    }

    fn set_posting(&mut self, value: &str, line: usize) -> Result<(), String> {
        if self.ctx.current_form().is_some() {
            return Err(line_error(
                line,
                "'posting' is only allowed inside a document",
            ));
        }
        match self.ctx.current_object() {
            Some((false, object)) if self.ctx.current_section().is_none() => {
                self.model.documents[object].posting = parse_bool(value, line)?;
                Ok(())
            }
            _ => Err(line_error(
                line,
                "'posting' is only allowed inside a document",
            )),
        }
    }

    fn set_number_length(&mut self, value: &str, line: usize) -> Result<(), String> {
        let length = parse_number_length(value, line)?;
        match self.ctx {
            Ctx::Object {
                catalog: false,
                object,
            } => {
                self.model.documents[object].number_length = length;
                Ok(())
            }
            _ => Err(line_error(
                line,
                "'number_length' is only allowed inside a document",
            )),
        }
    }

    fn set_number_auto(&mut self, value: &str, line: usize) -> Result<(), String> {
        let auto = parse_bool(value, line)?;
        match self.ctx {
            Ctx::Object {
                catalog: false,
                object,
            } => {
                self.model.documents[object].number_auto = auto;
                Ok(())
            }
            _ => Err(line_error(
                line,
                "'number_auto' is only allowed inside a document",
            )),
        }
    }

    fn set_number_periodicity(&mut self, value: &str, line: usize) -> Result<(), String> {
        let periodicity = number_periodicity_from_text(value, line)?;
        match self.ctx {
            Ctx::Object {
                catalog: false,
                object,
            } => {
                self.model.documents[object].number_periodicity = periodicity;
                Ok(())
            }
            _ => Err(line_error(
                line,
                "'number_periodicity' is only allowed inside a document",
            )),
        }
    }

    fn set_code_length(&mut self, value: &str, line: usize) -> Result<(), String> {
        let length = parse_number_length(value, line)?;
        match self.ctx {
            Ctx::Object {
                catalog: true,
                object,
            } => {
                self.model.catalogs[object].code_length = length;
                Ok(())
            }
            _ => Err(line_error(
                line,
                "'code_length' is only allowed inside a catalog",
            )),
        }
    }

    fn push_attribute(&mut self, value: &str, line: usize) -> Result<(), String> {
        let name = parse_name(value, line, "attribute")?;
        if self.ctx.current_form().is_some() {
            return Err(line_error(
                line,
                "'attribute' is not allowed inside a form; use 'form_attribute'",
            ));
        }
        if let Some((catalog, object, section)) = self.ctx.current_section() {
            let tabular = tabular_at(&mut self.model, catalog, object, section);
            parse_unique(
                tabular.attributes.iter().map(|a| a.name.as_str()),
                &name,
                "attribute",
                line,
            )?;
            tabular
                .attributes
                .push(AttrDef::new(name, "", TypeDef::String));
            let attr = tabular.attributes.len() - 1;
            self.ctx = Ctx::TabularAttr {
                catalog,
                object,
                section,
                attr,
            };
        } else if let Some((catalog, object)) = self.ctx.current_object() {
            let attrs = object_at(&mut self.model, catalog, object).attributes_mut();
            parse_unique(
                attrs.iter().map(|a| a.name.as_str()),
                &name,
                "attribute",
                line,
            )?;
            attrs.push(AttrDef::new(name, "", TypeDef::String));
            let attr = attrs.len() - 1;
            self.ctx = Ctx::ObjectAttr {
                catalog,
                object,
                attr,
            };
        } else {
            return Err(line_error(
                line,
                "'attribute' is only allowed inside an object or tabular section",
            ));
        }
        Ok(())
    }

    fn push_tabular(&mut self, value: &str, line: usize) -> Result<(), String> {
        let name = parse_name(value, line, "tabular section")?;
        match self.ctx.current_object() {
            Some((catalog, object)) => {
                let sections = object_at(&mut self.model, catalog, object).tabular_sections_mut();
                parse_unique(
                    sections.iter().map(|s| s.name.as_str()),
                    &name,
                    "tabular section",
                    line,
                )?;
                sections.push(TabularDef::new(name, ""));
                let section = sections.len() - 1;
                self.ctx = Ctx::Tabular {
                    catalog,
                    object,
                    section,
                };
                Ok(())
            }
            _ => Err(line_error(
                line,
                "'tabular' is only allowed inside an object",
            )),
        }
    }

    fn set_module(&mut self, value: &str, line: usize) -> Result<(), String> {
        let module = unescape(value, line)?;
        match self.ctx {
            Ctx::Form {
                catalog,
                object,
                form,
            } => form_at(&mut self.model, catalog, object, form).module = module,
            Ctx::CommonModule { module: index } => {
                self.model.common_modules[index].module = module
            }
            Ctx::FormElement { .. } | Ctx::FormAttr { .. } | Ctx::FormCommand { .. } => {
                return Err(line_error(
                    line,
                    "'module' is not allowed inside a form element, attribute or command",
                ));
            }
            _ => match self.ctx.current_object() {
                Some((catalog, object)) => {
                    *object_at(&mut self.model, catalog, object).module_mut() = module;
                }
                None => {
                    return Err(line_error(
                        line,
                        "'module' is only allowed inside an object or form",
                    ));
                }
            },
        }
        Ok(())
    }

    fn push_form(&mut self, value: &str, line: usize) -> Result<(), String> {
        let name = parse_name(value, line, "form")?;
        match self.ctx.current_object() {
            Some((catalog, object)) => {
                let forms = object_at(&mut self.model, catalog, object).forms_mut();
                parse_unique(forms.iter().map(|f| f.name.as_str()), &name, "form", line)?;
                forms.push(FormDef::new(name, "", FormKind::Item));
                let form = forms.len() - 1;
                self.ctx = Ctx::Form {
                    catalog,
                    object,
                    form,
                };
                Ok(())
            }
            None => Err(line_error(line, "'form' is only allowed inside an object")),
        }
    }

    fn push_form_attribute(&mut self, value: &str, line: usize) -> Result<(), String> {
        let name = parse_name(value, line, "form attribute")?;
        match self.ctx.current_form() {
            Some((catalog, object, form_index)) => {
                let form = form_at(&mut self.model, catalog, object, form_index);
                parse_unique(
                    form.attributes.iter().map(|a| a.name.as_str()),
                    &name,
                    "form attribute",
                    line,
                )?;
                form.attributes.push(FormAttrDef::new(name, ""));
                let attr = form.attributes.len() - 1;
                self.ctx = Ctx::FormAttr {
                    catalog,
                    object,
                    form: form_index,
                    attr,
                };
                Ok(())
            }
            None => Err(line_error(
                line,
                "'form_attribute' is only allowed inside a form",
            )),
        }
    }

    fn push_form_command(&mut self, value: &str, line: usize) -> Result<(), String> {
        let name = parse_name(value, line, "form command")?;
        match self.ctx.current_form() {
            Some((catalog, object, form_index)) => {
                let form = form_at(&mut self.model, catalog, object, form_index);
                parse_unique(
                    form.commands.iter().map(|c| c.name.as_str()),
                    &name,
                    "form command",
                    line,
                )?;
                form.commands.push(FormCommandDef::new(name, ""));
                let command = form.commands.len() - 1;
                self.ctx = Ctx::FormCommand {
                    catalog,
                    object,
                    form: form_index,
                    command,
                };
                Ok(())
            }
            None => Err(line_error(
                line,
                "'form_command' is only allowed inside a form",
            )),
        }
    }

    fn set_type_hint(&mut self, value: &str, line: usize) -> Result<(), String> {
        let hint = unescape(value, line)?;
        match self.ctx {
            Ctx::FormAttr {
                catalog,
                object,
                form,
                attr,
            } => {
                form_at(&mut self.model, catalog, object, form).attributes[attr].ty_hint =
                    Some(hint);
                Ok(())
            }
            _ => Err(line_error(
                line,
                "'type_hint' is only allowed inside a form attribute",
            )),
        }
    }

    fn set_form_attr_main(&mut self, value: &str, line: usize) -> Result<(), String> {
        let main = parse_bool(value, line)?;
        match self.ctx {
            Ctx::FormAttr {
                catalog,
                object,
                form,
                attr,
            } => {
                form_at(&mut self.model, catalog, object, form).attributes[attr].main = main;
                Ok(())
            }
            _ => Err(line_error(
                line,
                "'main' is only allowed inside a form attribute",
            )),
        }
    }

    fn set_form_command_action(&mut self, value: &str, line: usize) -> Result<(), String> {
        let action = unescape(value, line)?;
        match self.ctx {
            Ctx::FormCommand {
                catalog,
                object,
                form,
                command,
            } => {
                form_at(&mut self.model, catalog, object, form).commands[command].action =
                    Some(action);
                Ok(())
            }
            _ => Err(line_error(
                line,
                "'action' is only allowed inside a form command",
            )),
        }
    }

    fn push_element(&mut self, value: &str, line: usize) -> Result<(), String> {
        let name = parse_name(value, line, "form element")?;
        match self.ctx.current_form() {
            Some((catalog, object, form_index)) => {
                let form = form_at(&mut self.model, catalog, object, form_index);
                parse_unique(
                    form.elements.iter().map(|e| e.name.as_str()),
                    &name,
                    "form element",
                    line,
                )?;
                form.elements.push(FormElementDef::new(name, ""));
                let element = form.elements.len() - 1;
                self.ctx = Ctx::FormElement {
                    catalog,
                    object,
                    form: form_index,
                    element,
                };
                Ok(())
            }
            None => Err(line_error(line, "'element' is only allowed inside a form")),
        }
    }

    fn set_kind(&mut self, value: &str, line: usize) -> Result<(), String> {
        match self.ctx {
            Ctx::Form {
                catalog,
                object,
                form,
            } => {
                form_at(&mut self.model, catalog, object, form).kind =
                    form_kind_from_text(value, line)?;
            }
            Ctx::FormElement {
                catalog,
                object,
                form,
                element,
            } => {
                element_at(&mut self.model, catalog, object, form, element).kind =
                    unescape(value, line)?;
            }
            Ctx::AccumulationRegister { register } => {
                self.model.accumulation_registers[register].kind = acc_kind_from_text(value, line)?;
            }
            _ => {
                return Err(line_error(
                    line,
                    "'kind' is only allowed inside a form, form element or accumulation register",
                ));
            }
        }
        Ok(())
    }

    fn set_data_path(&mut self, value: &str, line: usize) -> Result<(), String> {
        let data_path = unescape(value, line)?;
        match self.ctx {
            Ctx::FormElement {
                catalog,
                object,
                form,
                element,
            } => {
                element_at(&mut self.model, catalog, object, form, element).data_path =
                    Some(data_path);
            }
            _ => {
                return Err(line_error(
                    line,
                    "'data_path' is only allowed inside a form element",
                ));
            }
        }
        Ok(())
    }

    fn set_title(&mut self, value: &str, line: usize) -> Result<(), String> {
        let title = unescape(value, line)?;
        match self.ctx {
            Ctx::FormElement {
                catalog,
                object,
                form,
                element,
            } => {
                element_at(&mut self.model, catalog, object, form, element).title = Some(title);
            }
            Ctx::FormAttr {
                catalog,
                object,
                form,
                attr,
            } => {
                form_at(&mut self.model, catalog, object, form).attributes[attr].title = title;
            }
            Ctx::FormCommand {
                catalog,
                object,
                form,
                command,
            } => {
                form_at(&mut self.model, catalog, object, form).commands[command].title = title;
            }
            _ => {
                return Err(line_error(
                    line,
                    "'title' is only allowed inside a form element, attribute or command",
                ));
            }
        }
        Ok(())
    }

    fn set_type(&mut self, value: &str, line: usize) -> Result<(), String> {
        let ty = type_from_text(value, line)?;
        match self.ctx {
            Ctx::ObjectAttr {
                catalog,
                object,
                attr,
            } => attr_at(&mut self.model, catalog, object, None, attr).ty = ty,
            Ctx::TabularAttr {
                catalog,
                object,
                section,
                attr,
            } => attr_at(&mut self.model, catalog, object, Some(section), attr).ty = ty,
            Ctx::AccumulationField {
                register,
                field,
                resource,
            } => register_field_at(&mut self.model, true, register, field, resource).ty = ty,
            Ctx::InformationField {
                register,
                field,
                resource,
            } => register_field_at(&mut self.model, false, register, field, resource).ty = ty,
            _ => {
                return Err(line_error(
                    line,
                    "'type' is only allowed inside an attribute",
                ));
            }
        }
        Ok(())
    }

    fn set_required(&mut self, value: &str, line: usize) -> Result<(), String> {
        let required = parse_bool(value, line)?;
        match self.ctx {
            Ctx::ObjectAttr {
                catalog,
                object,
                attr,
            } => attr_at(&mut self.model, catalog, object, None, attr).required = required,
            Ctx::TabularAttr {
                catalog,
                object,
                section,
                attr,
            } => {
                attr_at(&mut self.model, catalog, object, Some(section), attr).required = required
            }
            Ctx::AccumulationField {
                register,
                field,
                resource,
            } => {
                register_field_at(&mut self.model, true, register, field, resource).required =
                    required
            }
            Ctx::InformationField {
                register,
                field,
                resource,
            } => {
                register_field_at(&mut self.model, false, register, field, resource).required =
                    required
            }
            _ => {
                return Err(line_error(
                    line,
                    "'required' is only allowed inside an attribute",
                ));
            }
        }
        Ok(())
    }
}

fn object_at(model: &mut ConfigModel, catalog: bool, index: usize) -> &mut dyn ObjectDef {
    if catalog {
        &mut model.catalogs[index]
    } else {
        &mut model.documents[index]
    }
}

fn tabular_at(
    model: &mut ConfigModel,
    catalog: bool,
    object: usize,
    section: usize,
) -> &mut TabularDef {
    if catalog {
        &mut model.catalogs[object].tabular_sections[section]
    } else {
        &mut model.documents[object].tabular_sections[section]
    }
}

fn attr_at(
    model: &mut ConfigModel,
    catalog: bool,
    object: usize,
    section: Option<usize>,
    attr: usize,
) -> &mut AttrDef {
    match (catalog, section) {
        (true, None) => &mut model.catalogs[object].attributes[attr],
        (false, None) => &mut model.documents[object].attributes[attr],
        (true, Some(section)) => &mut model.catalogs[object].tabular_sections[section].attributes[attr],
        (false, Some(section)) => {
            &mut model.documents[object].tabular_sections[section].attributes[attr]
        }
    }
}

fn register_field_at(
    model: &mut ConfigModel,
    accumulation: bool,
    register: usize,
    field: usize,
    resource: bool,
) -> &mut AttrDef {
    if accumulation {
        let reg = &mut model.accumulation_registers[register];
        if resource {
            &mut reg.resources[field]
        } else {
            &mut reg.dimensions[field]
        }
    } else {
        let reg = &mut model.information_registers[register];
        if resource {
            &mut reg.resources[field]
        } else {
            &mut reg.dimensions[field]
        }
    }
}

fn form_at(model: &mut ConfigModel, catalog: bool, object: usize, form: usize) -> &mut FormDef {
    if catalog {
        &mut model.catalogs[object].forms[form]
    } else {
        &mut model.documents[object].forms[form]
    }
}

fn element_at(
    model: &mut ConfigModel,
    catalog: bool,
    object: usize,
    form: usize,
    element: usize,
) -> &mut FormElementDef {
    if catalog {
        &mut model.catalogs[object].forms[form].elements[element]
    } else {
        &mut model.documents[object].forms[form].elements[element]
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::demo::demo_configuration;

    #[test]
    fn new_object_kinds_round_trip_through_model_preserved_objects() {
        use crate::meta::{Configuration, MetadataObject, ObjectKind};
        let empty = |kind: ObjectKind, name: &str| MetadataObject {
            name: name.into(),
            synonym: format!("{} синоним", name),
            kind,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let objects = vec![
            empty(ObjectKind::ChartOfAccounts, "ПланСчетов"),
            empty(ObjectKind::ChartOfCharacteristicTypes, "ПланХарактеристик"),
            empty(ObjectKind::ChartOfCalculationTypes, "ПланРасчета"),
            empty(ObjectKind::AccountingRegister, "РегистрБухгалтерии"),
            empty(ObjectKind::CalculationRegister, "РегистрРасчета"),
            empty(ObjectKind::ExchangePlan, "ПланОбмена"),
            empty(ObjectKind::FilterCriterion, "Критерий"),
            empty(ObjectKind::Sequence, "Последовательность"),
            empty(ObjectKind::ExternalDataSource, "ВнешнийИсточник"),
        ];
        let config = Configuration {
            name: "НовыеВиды".into(),
            synonym: "Новые виды".into(),
            version: "1.0".into(),
            object_tables: Vec::new(),
            objects: objects.clone(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let model = ConfigModel::from_configuration(&config);
        assert!(model.catalogs.is_empty());
        assert_eq!(model.preserved_objects.len(), objects.len());
        let back = model.to_configuration();
        assert_eq!(back.objects.len(), objects.len());
        for original in &objects {
            let restored = back
                .object(&original.name)
                .unwrap_or_else(|| panic!("missing preserved object {}", original.name));
            assert_eq!(restored.kind, original.kind);
            assert_eq!(restored.synonym, original.synonym);
        }
        let text = model.save_to_str();
        let parsed = ConfigModel::load_from_str(&text).expect("parse new kinds model");
        assert_eq!(parsed.preserved_objects.len(), objects.len());
        assert_eq!(parsed.to_configuration().objects.len(), objects.len());
    }

    #[test]
    fn preserved_objects_round_trip_through_model_text_and_configuration() {
        use crate::meta::{Configuration, FormKind, FormMeta, MetadataObject, ObjectKind};
        let empty = |kind: ObjectKind, name: &str, synonym: &str| MetadataObject {
            name: name.into(),
            synonym: synonym.into(),
            kind,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let layout = crate::meta::form_layout::FormLayout {
            elements: vec![crate::meta::form_layout::FormLayoutElement {
                tag: 29,
                name: "Кнопка".into(),
                geometry: Some((1.0, 2.0, 3.0, 4.0)),
                parent: None,
                ..Default::default()
            }],
            module: "Процедура Тест()\nКонецПроцедуры".into(),
            ..Default::default()
        };
        let mut enum_obj = empty(ObjectKind::Enumeration, "СтавкиНДС", "Ставки НДС");
        enum_obj.forms.push(FormMeta {
            name: "ФормаЭлемента".into(),
            kind: FormKind::Item,
            module: "Процедура Тест()\nКонецПроцедуры".into(),
            layout: Some(layout),
        });
        let config = Configuration {
            name: "Бухгалтерия".into(),
            synonym: "Бухгалтерия".into(),
            version: "3.0".into(),
            object_tables: Vec::new(),
            objects: vec![
                empty(ObjectKind::Catalog, "Валюты", "Валюты"),
                enum_obj,
                empty(ObjectKind::Report, "Оборотка", "Оборотка"),
            ],
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let model = ConfigModel::from_configuration(&config);
        assert_eq!(model.catalogs.len(), 1);
        assert_eq!(model.preserved_objects.len(), 2);
        let back = model.to_configuration();
        assert_eq!(back.object("СтавкиНДС").unwrap().kind, ObjectKind::Enumeration);
        assert_eq!(
            back.object("СтавкиНДС").unwrap().forms[0].module,
            "Процедура Тест()\nКонецПроцедуры"
        );
        let layout = back.object("СтавкиНДС").unwrap().forms[0]
            .layout
            .as_ref()
            .expect("layout preserved");
        assert_eq!(layout.elements.len(), 1);
        assert_eq!(layout.elements[0].geometry, Some((1.0, 2.0, 3.0, 4.0)));
        assert_eq!(back.object("Оборотка").unwrap().kind, ObjectKind::Report);
        let text = model.save_to_str();
        let parsed = ConfigModel::load_from_str(&text).expect("parse preserved model");
        assert_eq!(parsed, model);
        assert_eq!(parsed.preserved_objects.len(), 2);

        let mut editable = model.clone();
        editable
            .add_preserved_attribute(
                "СтавкиНДС",
                AttrDef::new("Ставка", "Ставка НДС", TypeDef::Number { precision: 5, scale: 2 }),
            )
            .unwrap();
        editable
            .rename_preserved_attribute("СтавкиНДС", "Ставка", "Процент")
            .unwrap();
        editable
            .set_preserved_attribute_synonym("СтавкиНДС", "Процент", "Процент НДС")
            .unwrap();
        editable
            .set_preserved_attribute_required("СтавкиНДС", "Процент", true)
            .unwrap();
        editable
            .set_preserved_attribute_type(
                "СтавкиНДС",
                "Процент",
                TypeDef::Number { precision: 10, scale: 3 },
            )
            .unwrap();
        editable
            .set_preserved_object_module("СтавкиНДС", "Процедура Модуль()\nКонецПроцедуры")
            .unwrap();
        let exported = editable.to_configuration();
        let attr = &exported.object("СтавкиНДС").unwrap().attributes[0];
        assert_eq!(attr.name, "Процент");
        assert_eq!(attr.synonym, "Процент НДС");
        assert!(attr.required);
        assert_eq!(attr.ty, crate::meta::TypeDef::Number { length: 10, precision: 3 });
        assert_eq!(
            exported.object("СтавкиНДС").unwrap().module,
            "Процедура Модуль()\nКонецПроцедуры"
        );
        editable.remove_preserved_attribute("СтавкиНДС", "Процент").unwrap();
        assert!(editable
            .to_configuration()
            .object("СтавкиНДС")
            .unwrap()
            .attributes
            .is_empty());
        assert!(editable
            .add_preserved_attribute("НетТакого", AttrDef::new("X", "X", TypeDef::String))
            .is_err());

        editable
            .add_preserved_tabular_section("СтавкиНДС", TabularDef::new("Строки", "Строки"))
            .unwrap();
        editable
            .add_preserved_tabular_attribute(
                "СтавкиНДС",
                "Строки",
                AttrDef::new("Сумма", "Сумма", TypeDef::String),
            )
            .unwrap();
        editable
            .rename_preserved_tabular_attribute("СтавкиНДС", "Строки", "Сумма", "Итого")
            .unwrap();
        editable
            .set_preserved_tabular_attribute_synonym("СтавкиНДС", "Строки", "Итого", "Итог")
            .unwrap();
        editable
            .set_preserved_tabular_attribute_type(
                "СтавкиНДС",
                "Строки",
                "Итого",
                TypeDef::Number { precision: 12, scale: 2 },
            )
            .unwrap();
        editable
            .set_preserved_tabular_attribute_required("СтавкиНДС", "Строки", "Итого", true)
            .unwrap();
        editable
            .set_preserved_tabular_section_synonym("СтавкиНДС", "Строки", "Строки НДС")
            .unwrap();
        editable
            .set_preserved_form_module(
                "СтавкиНДС",
                "ФормаЭлемента",
                "Процедура Новая()\nКонецПроцедуры",
            )
            .unwrap();
        editable
            .rename_preserved_form("СтавкиНДС", "ФормаЭлемента", "ФормаНовая")
            .unwrap();
        let exported = editable.to_configuration();
        let object = exported.object("СтавкиНДС").unwrap();
        let section = object.tabular_section("Строки").unwrap();
        assert_eq!(section.synonym, "Строки НДС");
        let attr = &section.attributes[0];
        assert_eq!(attr.name, "Итого");
        assert_eq!(attr.synonym, "Итог");
        assert!(attr.required);
        assert_eq!(
            attr.ty,
            crate::meta::TypeDef::Number { length: 12, precision: 2 }
        );
        let form = &object.forms[0];
        assert_eq!(form.name, "ФормаНовая");
        assert_eq!(form.module, "Процедура Новая()\nКонецПроцедуры");
        assert_eq!(
            form.layout.as_ref().unwrap().module,
            "Процедура Новая()\nКонецПроцедуры"
        );
        assert_eq!(form.layout.as_ref().unwrap().elements.len(), 1);
        editable
            .remove_preserved_tabular_attribute("СтавкиНДС", "Строки", "Итого")
            .unwrap();
        assert!(editable
            .to_configuration()
            .object("СтавкиНДС")
            .unwrap()
            .tabular_section("Строки")
            .unwrap()
            .attributes
            .is_empty());
        editable
            .remove_preserved_tabular_section("СтавкиНДС", "Строки")
            .unwrap();
        editable
            .add_preserved_form("СтавкиНДС", "НоваяФорма")
            .unwrap();
        assert_eq!(
            editable.to_configuration().object("СтавкиНДС").unwrap().forms.len(),
            2
        );
        assert!(editable
            .add_preserved_form("СтавкиНДС", "НоваяФорма")
            .is_err());
        editable
            .remove_preserved_form("СтавкиНДС", "НоваяФорма")
            .unwrap();
        assert_eq!(
            editable.to_configuration().object("СтавкиНДС").unwrap().forms.len(),
            1
        );
        editable
            .add_preserved_form_element("СтавкиНДС", "ФормаНовая", "Поле1", 29)
            .unwrap();
        assert!(editable
            .add_preserved_form_element("СтавкиНДС", "ФормаНовая", "Поле1", 29)
            .is_err());
        editable
            .rename_preserved_form_element("СтавкиНДС", "ФормаНовая", "Поле1", "Поле2")
            .unwrap();
        editable
            .set_preserved_form_element_tag("СтавкиНДС", "ФормаНовая", "Поле2", 22)
            .unwrap();
        let exported = editable.to_configuration();
        let elements = &exported.object("СтавкиНДС").unwrap().forms[0]
            .layout
            .as_ref()
            .unwrap()
            .elements;
        assert_eq!(elements.len(), 2);
        assert_eq!(elements[0].name, "Кнопка");
        assert_eq!(elements[1].name, "Поле2");
        assert_eq!(elements[1].tag, 22);
        editable
            .remove_preserved_form_element("СтавкиНДС", "ФормаНовая", "Поле2")
            .unwrap();
        let exported = editable.to_configuration();
        let elements = &exported.object("СтавкиНДС").unwrap().forms[0]
            .layout
            .as_ref()
            .unwrap()
            .elements;
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0].name, "Кнопка");
    }

    fn sample_model() -> ConfigModel {
        let mut model = ConfigModel::new("Учёт", "Учёт");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Наименование", "Наименование", TypeDef::String),
            )
            .unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new(
                    "Цена",
                    "Цена",
                    TypeDef::Number {
                        precision: 15,
                        scale: 2,
                    },
                ),
            )
            .unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        model.set_document_posting("Заказы", true).unwrap();
        model
            .add_attribute(
                &ObjectRef::document("Заказы"),
                AttrDef::new("Комментарий", "Комментарий", TypeDef::String),
            )
            .unwrap();
        model
            .add_tabular_section(
                &ObjectRef::document("Заказы"),
                TabularDef::new("Товары", "Товары"),
            )
            .unwrap();
        model
            .add_tabular_attribute(
                &ObjectRef::document("Заказы"),
                "Товары",
                AttrDef::new(
                    "Номенклатура",
                    "Номенклатура",
                    TypeDef::Ref {
                        to: "Номенклатура".into(),
                    },
                ),
            )
            .unwrap();
        model
    }

    #[test]
    fn add_and_remove_catalog() {
        let mut model = ConfigModel::default();
        model.add_catalog("Товары", "Товары").unwrap();
        assert_eq!(model.catalogs.len(), 1);
        assert!(model.catalog("Товары").is_some());
        model.remove_catalog("Товары").unwrap();
        assert!(model.catalogs.is_empty());
        assert!(matches!(
            model.remove_catalog("Товары"),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn add_and_remove_document_with_posting() {
        let mut model = ConfigModel::default();
        model.add_document("Заказы", "Заказы").unwrap();
        assert!(!model.document("Заказы").unwrap().posting);
        model.set_document_posting("Заказы", true).unwrap();
        assert!(model.document("Заказы").unwrap().posting);
        model.remove_document("Заказы").unwrap();
        assert!(model.documents.is_empty());
        assert!(matches!(
            model.set_document_posting("Заказы", true),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn duplicate_and_empty_names_are_rejected() {
        let mut model = ConfigModel::default();
        model.add_catalog("А", "").unwrap();
        assert!(matches!(
            model.add_catalog("А", ""),
            Err(ModelError::DuplicateName {
                kind: "catalog",
                ..
            })
        ));
        assert!(matches!(
            model.add_catalog("   ", ""),
            Err(ModelError::EmptyName)
        ));

        // Catalogs and documents are separate collections, so the same name is
        // allowed in each (1C keeps names unique per metadata class).
        model.add_document("А", "").unwrap();
        assert!(matches!(
            model.add_document("А", ""),
            Err(ModelError::DuplicateName {
                kind: "document",
                ..
            })
        ));

        model
            .add_attribute(
                &ObjectRef::catalog("А"),
                AttrDef::new("Реквизит", "", TypeDef::String),
            )
            .unwrap();
        assert!(matches!(
            model.add_attribute(
                &ObjectRef::catalog("А"),
                AttrDef::new("Реквизит", "", TypeDef::String)
            ),
            Err(ModelError::DuplicateName {
                kind: "attribute",
                ..
            })
        ));
    }

    #[test]
    fn rename_catalog_updates_ref_types() {
        let mut model = sample_model();
        assert_eq!(
            model.document("Заказы").unwrap().tabular_sections[0].attributes[0].ty,
            TypeDef::Ref {
                to: "Номенклатура".into()
            }
        );
        model.rename_catalog("Номенклатура", "Товары").unwrap();
        assert!(model.catalog("Номенклатура").is_none());
        assert!(model.catalog("Товары").is_some());
        assert_eq!(
            model.document("Заказы").unwrap().tabular_sections[0].attributes[0].ty,
            TypeDef::Ref {
                to: "Товары".into()
            }
        );

        model.add_catalog("Другое", "").unwrap();
        assert!(matches!(
            model.rename_catalog("Товары", "Другое"),
            Err(ModelError::DuplicateName {
                kind: "catalog",
                ..
            })
        ));
        assert!(matches!(
            model.rename_catalog("Нет", "Есть"),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn rename_document_updates_ref_types() {
        let mut model = sample_model();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new(
                    "Заказ",
                    "",
                    TypeDef::Ref {
                        to: "Заказы".into(),
                    },
                ),
            )
            .unwrap();
        model.rename_document("Заказы", "Продажи").unwrap();
        assert!(model.document("Продажи").is_some());
        assert_eq!(
            model.catalog("Номенклатура").unwrap().attributes[2].ty,
            TypeDef::Ref {
                to: "Продажи".into()
            }
        );
    }

    #[test]
    fn attribute_types_and_flags() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "").unwrap();
        let object = ObjectRef::catalog("С");
        let types = [
            TypeDef::String,
            TypeDef::Number {
                precision: 10,
                scale: 3,
            },
            TypeDef::Date,
            TypeDef::Bool,
            TypeDef::Ref { to: "С".into() },
            TypeDef::Any,
        ];
        for (index, ty) in types.iter().enumerate() {
            model
                .add_attribute(&object, AttrDef::new(format!("Р{}", index), "", ty.clone()))
                .unwrap();
        }
        let attrs = &model.catalog("С").unwrap().attributes;
        assert_eq!(attrs.len(), 6);
        for (index, ty) in types.iter().enumerate() {
            assert_eq!(&attrs[index].ty, ty);
        }

        model
            .set_attribute_type(
                &object,
                "Р0",
                TypeDef::Number {
                    precision: 5,
                    scale: 1,
                },
            )
            .unwrap();
        model.set_attribute_required(&object, "Р2", true).unwrap();
        model.rename_attribute(&object, "Р1", "Сумма").unwrap();
        model.remove_attribute(&object, "Р3").unwrap();

        let attrs = &model.catalog("С").unwrap().attributes;
        assert_eq!(attrs.len(), 5);
        assert_eq!(
            attrs[0].ty,
            TypeDef::Number {
                precision: 5,
                scale: 1
            }
        );
        assert!(attrs[2].required);
        assert_eq!(attrs[1].name, "Сумма");
        assert!(matches!(
            model.rename_attribute(&object, "Сумма", "Р0"),
            Err(ModelError::DuplicateName {
                kind: "attribute",
                ..
            })
        ));
        assert!(matches!(
            model.remove_attribute(&object, "Нет"),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn tabular_section_editing() {
        let mut model = ConfigModel::default();
        model.add_document("Д", "").unwrap();
        let object = ObjectRef::document("Д");
        model
            .add_tabular_section(&object, TabularDef::new("Товары", "Товары"))
            .unwrap();
        assert!(matches!(
            model.add_tabular_section(&object, TabularDef::new("Товары", "")),
            Err(ModelError::DuplicateName {
                kind: "tabular section",
                ..
            })
        ));

        model
            .add_tabular_attribute(
                &object,
                "Товары",
                AttrDef::new(
                    "Товар",
                    "",
                    TypeDef::Ref {
                        to: "Номенклатура".into(),
                    },
                ),
            )
            .unwrap();
        model
            .add_tabular_attribute(
                &object,
                "Товары",
                AttrDef::new(
                    "Количество",
                    "",
                    TypeDef::Number {
                        precision: 12,
                        scale: 0,
                    },
                ),
            )
            .unwrap();
        assert!(matches!(
            model.add_tabular_attribute(
                &object,
                "Товары",
                AttrDef::new("Товар", "", TypeDef::String)
            ),
            Err(ModelError::DuplicateName {
                kind: "attribute",
                ..
            })
        ));

        model
            .set_tabular_attribute_type(
                &object,
                "Товары",
                "Количество",
                TypeDef::Number {
                    precision: 12,
                    scale: 3,
                },
            )
            .unwrap();
        model
            .set_tabular_attribute_required(&object, "Товары", "Количество", true)
            .unwrap();
        model
            .rename_tabular_attribute(&object, "Товары", "Товар", "Номенклатура")
            .unwrap();
        model
            .remove_tabular_attribute(&object, "Товары", "Номенклатура")
            .unwrap();

        let section = &model.document("Д").unwrap().tabular_sections[0];
        assert_eq!(section.attributes.len(), 1);
        assert_eq!(
            section.attributes[0].ty,
            TypeDef::Number {
                precision: 12,
                scale: 3
            }
        );
        assert!(section.attributes[0].required);

        model
            .rename_tabular_section(&object, "Товары", "Строки")
            .unwrap();
        assert_eq!(
            model.document("Д").unwrap().tabular_sections[0].name,
            "Строки"
        );
        model.remove_tabular_section(&object, "Строки").unwrap();
        assert!(model.document("Д").unwrap().tabular_sections.is_empty());
    }

    #[test]
    fn from_configuration_imports_demo() {
        let model = ConfigModel::from_configuration(&demo_configuration());
        assert_eq!(model.name, "Учёт");
        assert_eq!(model.catalogs.len(), 1);
        assert_eq!(model.documents.len(), 1);

        let catalog = model.catalog("Номенклатура").unwrap();
        assert_eq!(catalog.attributes.len(), 2);
        assert_eq!(catalog.attributes[0].ty, TypeDef::String);
        assert_eq!(
            catalog.attributes[1].ty,
            TypeDef::Number {
                precision: 15,
                scale: 2
            }
        );

        let document = model.document("Заказы").unwrap();
        assert!(document.posting);
        assert_eq!(document.tabular_sections[0].name, "Товары");
        assert_eq!(document.tabular_sections[0].attributes.len(), 5);
        assert_eq!(
            document.tabular_sections[0].attributes[0].ty,
            TypeDef::Ref {
                to: "Номенклатура".into()
            }
        );
    }

    #[test]
    fn to_configuration_exports_model() {
        let model = ConfigModel::from_configuration(&demo_configuration());
        let config = model.to_configuration();
        assert_eq!(config.name, "Учёт");
        // catalog, document, the demo accumulation register and the preserved report
        assert_eq!(config.objects.len(), 4);
        assert_eq!(
            config.object("РасчетСтоимостиЗаказа").map(|o| &o.kind),
            Some(&ObjectKind::Report)
        );
        let register = config.object("ОстаткиТоваров").unwrap();
        assert_eq!(register.kind, ObjectKind::AccumulationRegister);
        assert_eq!(register.attributes.len(), 2);
        assert!(config.subsystems.is_empty());
        assert!(config.version.is_empty());

        let catalog = config.object("Номенклатура").unwrap();
        assert_eq!(catalog.kind, ObjectKind::Catalog);
        assert_eq!(catalog.attributes[0].ty, meta::TypeDef::String { length: 0 });
        assert_eq!(
            catalog.attributes[1].ty,
            meta::TypeDef::Number {
                length: 15,
                precision: 2
            }
        );
        assert_eq!(catalog.forms.len(), 2);
        assert_eq!(catalog.forms[0].name, "ФормаСписка");
        assert_eq!(catalog.forms[0].kind, meta::FormKind::List);
        assert_eq!(catalog.forms[1].kind, meta::FormKind::Item);

        let document = config.object("Заказы").unwrap();
        assert_eq!(document.kind, ObjectKind::Document);
        assert!(document.posting);
        let section = document.tabular_section("Товары").unwrap();
        assert_eq!(section.attributes.len(), 5);
        assert_eq!(
            section.attributes[0].ty,
            meta::TypeDef::Ref {
                object: "Номенклатура".into()
            }
        );
    }

    #[test]
    fn conversion_round_trip_keeps_supported_fields() {
        let original = demo_configuration();
        let restored = ConfigModel::from_configuration(&original).to_configuration();
        assert_eq!(restored.name, original.name);
        assert_eq!(restored.synonym, original.synonym);
        // Registers are modeled; the report is preserved verbatim.
        assert_eq!(restored.objects.len(), 4);
        assert_eq!(
            restored.object("РасчетСтоимостиЗаказа").unwrap().kind,
            ObjectKind::Report
        );
        assert_eq!(
            restored.object("ОстаткиТоваров").unwrap().kind,
            ObjectKind::AccumulationRegister
        );
        let catalog = restored.object("Номенклатура").unwrap();
        assert_eq!(catalog.attributes.len(), 2);
        let document = restored.object("Заказы").unwrap();
        assert_eq!(
            document.tabular_section("Товары").unwrap().attributes.len(),
            5
        );
        // Forms round-trip by name/kind; form synonyms, modules and elements
        // have no place in `meta::FormMeta` and are dropped.
        assert_eq!(catalog.forms.len(), 2);
        assert_eq!(catalog.forms[0].name, "ФормаСписка");
        assert_eq!(catalog.forms[0].kind, meta::FormKind::List);
        assert!(document.module.is_empty());
    }

    #[test]
    fn save_load_round_trip_preserves_everything() {
        let mut model = sample_model();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Дата", "Дата", TypeDef::Date),
            )
            .unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Признак", "Признак", TypeDef::Bool),
            )
            .unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Любое", "", TypeDef::Any),
            )
            .unwrap();
        // Names with spaces, backslashes and line breaks must survive.
        model
            .add_catalog("Странное\\Имя\n2", "Синоним\nс переносом")
            .unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Странное\\Имя\n2"),
                AttrDef::new(
                    "Реквизит  с пробелами",
                    "Синоним  с пробелами",
                    TypeDef::String,
                ),
            )
            .unwrap();

        let text = model.save_to_str();
        assert!(text.starts_with(FORMAT_HEADER));
        let loaded = ConfigModel::load_from_str(&text).unwrap();
        assert_eq!(loaded, model);
    }

    #[test]
    fn save_load_round_trip_from_real_config_shape() {
        let model = ConfigModel::from_configuration(&demo_configuration());
        let loaded = ConfigModel::load_from_str(&model.save_to_str()).unwrap();
        assert_eq!(loaded, model);
    }

    #[test]
    fn load_preserves_order() {
        let mut model = ConfigModel::default();
        for name in ["Первый", "Второй", "Третий"] {
            model.add_catalog(name, name).unwrap();
        }
        model.add_document("Д1", "").unwrap();
        model.add_document("Д2", "").unwrap();
        let loaded = ConfigModel::load_from_str(&model.save_to_str()).unwrap();
        let catalogs: Vec<&str> = loaded.catalogs.iter().map(|c| c.name.as_str()).collect();
        let documents: Vec<&str> = loaded.documents.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(catalogs, vec!["Первый", "Второй", "Третий"]);
        assert_eq!(documents, vec!["Д1", "Д2"]);
    }

    #[test]
    fn load_rejects_malformed_input_with_line_number() {
        assert!(ConfigModel::load_from_str("").is_err());

        let err = ConfigModel::load_from_str("remove1c-config 1\nnope x\n").unwrap_err();
        assert!(err.contains("line 2"), "{}", err);
        assert!(err.contains("unknown keyword"), "{}", err);

        let err =
            ConfigModel::load_from_str("remove1c-config 1\ncatalog А\n  type string\n").unwrap_err();
        assert!(err.contains("line 3"), "{}", err);

        let err = ConfigModel::load_from_str(
            "remove1c-config 1\ncatalog А\n  attribute Б\n    type number x\n",
        )
        .unwrap_err();
        assert!(err.contains("line 4"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 2\n").unwrap_err();
        assert!(err.contains("line 1"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 1\nname bad\\q\n").unwrap_err();
        assert!(err.contains("line 2"), "{}", err);
        assert!(err.contains("invalid escape"), "{}", err);

        let err =
            ConfigModel::load_from_str("remove1c-config 1\ncatalog А\n  posting true\n").unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
    }

    #[test]
    fn load_rejects_duplicate_names() {
        let err =
            ConfigModel::load_from_str("remove1c-config 1\ncatalog А\ncatalog А\n").unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("duplicate catalog"), "{}", err);

        let err = ConfigModel::load_from_str(
            "remove1c-config 1\ncatalog А\n  attribute Б\n  attribute Б\n",
        )
        .unwrap_err();
        assert!(err.contains("line 4"), "{}", err);
        assert!(err.contains("duplicate attribute"), "{}", err);

        let err =
            ConfigModel::load_from_str("remove1c-config 1\ndocument Д\n  tabular Т\n  tabular Т\n")
                .unwrap_err();
        assert!(err.contains("line 4"), "{}", err);
        assert!(err.contains("duplicate tabular section"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 1\ncatalog \n").unwrap_err();
        assert!(err.contains("line 2"), "{}", err);
    }

    #[test]
    fn save_and_load_file_round_trip() {
        let model = sample_model();
        let path = std::env::temp_dir().join(format!(
            "remove1c-designer-{}-{}.cfg",
            std::process::id(),
            "round_trip"
        ));
        model.save_to_file(&path).unwrap();
        let loaded = ConfigModel::load_from_file(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(loaded, model);
    }

    #[test]
    fn imports_real_configuration_when_available() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = crate::storage::Cd1File::open(path).unwrap();
        let config = crate::meta::loader::load_configuration(&file).unwrap();
        let model = ConfigModel::from_configuration(&config);

        let catalog = model.catalog("Номенклатура").unwrap();
        assert_eq!(catalog.name, "Номенклатура");
        let document = model.document("Заказы").unwrap();
        // The real infobase numbers Заказы with 9 digits; the model must keep
        // the length so applying it does not shorten new numbers.
        assert_eq!(document.number_length, 9);
        let section = document
            .tabular_sections
            .iter()
            .find(|s| s.name == "Товары")
            .unwrap();
        assert_eq!(section.attributes.len(), 5);

        let loaded = ConfigModel::load_from_str(&model.save_to_str()).unwrap();
        assert_eq!(loaded, model);
    }

    #[test]
    fn from_configuration_keeps_numbering() {
        let model = ConfigModel::from_configuration(&demo_configuration());
        let document = model.document("Заказы").unwrap();
        assert_eq!(document.number_length, 8);
        assert!(document.number_auto);
        assert_eq!(
            document.number_periodicity,
            NumberPeriodicity::NonPeriodic
        );
        // A catalog's meta number_length is its code length.
        assert_eq!(model.catalog("Номенклатура").unwrap().code_length, 9);
    }

    #[test]
    fn to_configuration_exports_numbering() {
        let model = ConfigModel::from_configuration(&demo_configuration());
        let config = model.to_configuration();
        let document = config.object("Заказы").unwrap();
        assert_eq!(document.number_length, 8);
        assert!(document.number_auto);
        assert_eq!(config.object("Номенклатура").unwrap().number_length, 9);
    }

    #[test]
    fn numbering_text_round_trip() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "С").unwrap();
        model.add_document("Д", "Д").unwrap();
        model.set_catalog_code_length("С", 11).unwrap();
        model.set_document_number_length("Д", 9).unwrap();
        model.set_document_number_auto("Д", true).unwrap();
        model
            .set_document_number_periodicity("Д", NumberPeriodicity::Month)
            .unwrap();

        let text = model.save_to_str();
        assert!(text.contains("code_length 11"), "{}", text);
        assert!(text.contains("number_length 9"), "{}", text);
        assert!(text.contains("number_auto true"), "{}", text);
        assert!(text.contains("number_periodicity month"), "{}", text);
        assert_eq!(ConfigModel::load_from_str(&text).unwrap(), model);
    }

    #[test]
    fn old_format_without_numbering_uses_defaults() {
        let text = "remove1c-config 1\ncatalog А\n  synonym А\ndocument Д\n  synonym Д\n  posting true\n";
        let model = ConfigModel::load_from_str(text).unwrap();
        assert_eq!(model.catalog("А").unwrap().code_length, 0);
        let document = model.document("Д").unwrap();
        assert_eq!(document.number_length, 0);
        assert!(!document.number_auto);
        assert_eq!(
            document.number_periodicity,
            NumberPeriodicity::NonPeriodic
        );
    }

    #[test]
    fn numbering_setters_update_the_model() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "").unwrap();
        model.add_document("Д", "").unwrap();
        model.set_catalog_code_length("С", 5).unwrap();
        model.set_document_number_length("Д", 7).unwrap();
        model.set_document_number_auto("Д", true).unwrap();
        model
            .set_document_number_periodicity("Д", NumberPeriodicity::Day)
            .unwrap();

        let document = model.document("Д").unwrap();
        assert_eq!(document.number_length, 7);
        assert!(document.number_auto);
        assert_eq!(document.number_periodicity, NumberPeriodicity::Day);
        assert_eq!(model.catalog("С").unwrap().code_length, 5);
    }

    #[test]
    fn numbering_setters_validate_length_and_target() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "").unwrap();
        model.add_document("Д", "").unwrap();
        assert!(matches!(
            model.set_document_number_length("Д", MAX_NUMBER_LENGTH + 1),
            Err(ModelError::InvalidValue { .. })
        ));
        assert!(matches!(
            model.set_catalog_code_length("С", MAX_NUMBER_LENGTH + 1),
            Err(ModelError::InvalidValue { .. })
        ));
        assert!(matches!(
            model.set_document_number_length("Нет", 1),
            Err(ModelError::NotFound { .. })
        ));
        assert!(matches!(
            model.set_catalog_code_length("Нет", 1),
            Err(ModelError::NotFound { .. })
        ));
        // A rejected value leaves the model unchanged.
        assert_eq!(model.document("Д").unwrap().number_length, 0);
        assert_eq!(model.catalog("С").unwrap().code_length, 0);
        // The maximum itself is accepted.
        model
            .set_document_number_length("Д", MAX_NUMBER_LENGTH)
            .unwrap();
        model
            .set_catalog_code_length("С", MAX_NUMBER_LENGTH)
            .unwrap();
    }

    #[test]
    fn number_periodicity_round_trips_all_values() {
        for periodicity in [
            NumberPeriodicity::NonPeriodic,
            NumberPeriodicity::Year,
            NumberPeriodicity::Quarter,
            NumberPeriodicity::Month,
            NumberPeriodicity::Day,
        ] {
            let mut model = ConfigModel::default();
            model.add_document("Д", "").unwrap();
            model
                .set_document_number_periodicity("Д", periodicity)
                .unwrap();
            let loaded = ConfigModel::load_from_str(&model.save_to_str()).unwrap();
            assert_eq!(
                loaded.document("Д").unwrap().number_periodicity,
                periodicity
            );
        }
    }

    #[test]
    fn load_rejects_malformed_numbering() {
        let err = ConfigModel::load_from_str("remove1c-config 1\ndocument Д\n  number_length x\n")
            .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("invalid length"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 1\ndocument Д\n  number_length 99\n")
            .unwrap_err();
        assert!(err.contains("maximum"), "{}", err);

        let err =
            ConfigModel::load_from_str("remove1c-config 1\ndocument Д\n  number_auto да\n")
                .unwrap_err();
        assert!(err.contains("true or false"), "{}", err);

        let err = ConfigModel::load_from_str(
            "remove1c-config 1\ndocument Д\n  number_periodicity неделя\n",
        )
        .unwrap_err();
        assert!(err.contains("unknown number periodicity"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 1\ncatalog А\n  code_length -1\n")
            .unwrap_err();
        assert!(err.contains("invalid length"), "{}", err);
    }

    #[test]
    fn numbering_lines_are_only_allowed_in_their_object() {
        let err =
            ConfigModel::load_from_str("remove1c-config 1\ncatalog А\n  number_length 9\n")
                .unwrap_err();
        assert!(err.contains("only allowed inside a document"), "{}", err);

        let err =
            ConfigModel::load_from_str("remove1c-config 1\ndocument Д\n  code_length 9\n")
                .unwrap_err();
        assert!(err.contains("only allowed inside a catalog"), "{}", err);

        // Inside a document attribute the context is the attribute, not the
        // document.
        let err = ConfigModel::load_from_str(
            "remove1c-config 1\ndocument Д\n  attribute А\n    number_length 9\n",
        )
        .unwrap_err();
        assert!(err.contains("only allowed inside a document"), "{}", err);
    }

    #[test]
    fn form_add_remove_rename() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "").unwrap();
        let object = ObjectRef::catalog("С");
        model
            .add_form(
                &object,
                FormDef::new("ФормаСписка", "Форма списка", FormKind::List),
            )
            .unwrap();
        assert_eq!(model.catalog("С").unwrap().forms.len(), 1);
        assert_eq!(model.catalog("С").unwrap().forms[0].synonym, "Форма списка");
        assert!(matches!(
            model.add_form(&object, FormDef::new("ФормаСписка", "", FormKind::Item)),
            Err(ModelError::DuplicateName {
                kind: "form",
                ..
            })
        ));
        model
            .rename_form(&object, "ФормаСписка", "ФормаСписка2")
            .unwrap();
        assert_eq!(model.catalog("С").unwrap().forms[0].name, "ФормаСписка2");
        // Renaming to the same name is a no-op, not a duplicate error.
        model
            .rename_form(&object, "ФормаСписка2", "ФормаСписка2")
            .unwrap();
        model.remove_form(&object, "ФормаСписка2").unwrap();
        assert!(model.catalog("С").unwrap().forms.is_empty());
        assert!(matches!(
            model.remove_form(&object, "ФормаСписка2"),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn form_element_editing() {
        let mut model = ConfigModel::default();
        model.add_document("Д", "").unwrap();
        let object = ObjectRef::document("Д");
        model
            .add_form(&object, FormDef::new("Ф", "", FormKind::Item))
            .unwrap();
        model
            .add_form_element(&object, "Ф", FormElementDef::new("Список", "table"))
            .unwrap();
        model
            .add_form_element(&object, "Ф", FormElementDef::new("Код", "field"))
            .unwrap();
        assert!(matches!(
            model.add_form_element(&object, "Ф", FormElementDef::new("Код", "field")),
            Err(ModelError::DuplicateName {
                kind: "form element",
                ..
            })
        ));
        model
            .set_form_element_data_path(&object, "Ф", "Код", Some("Код".into()))
            .unwrap();
        model
            .set_form_element_title(&object, "Ф", "Код", Some("Код товара".into()))
            .unwrap();
        model
            .rename_form_element(&object, "Ф", "Список", "Таблица")
            .unwrap();
        let form = &model.document("Д").unwrap().forms[0];
        assert_eq!(form.elements.len(), 2);
        assert_eq!(form.elements[0].name, "Таблица");
        assert_eq!(form.elements[1].data_path.as_deref(), Some("Код"));
        assert_eq!(form.elements[1].title.as_deref(), Some("Код товара"));
        model.remove_form_element(&object, "Ф", "Таблица").unwrap();
        assert_eq!(model.document("Д").unwrap().forms[0].elements.len(), 1);
        assert!(matches!(
            model.remove_form_element(&object, "Ф", "Таблица"),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn add_form_rejects_duplicate_elements() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "").unwrap();
        let mut form = FormDef::new("Ф", "", FormKind::Item);
        form.elements.push(FormElementDef::new("Э", "field"));
        form.elements.push(FormElementDef::new("Э", "field"));
        assert!(matches!(
            model.add_form(&ObjectRef::catalog("С"), form),
            Err(ModelError::DuplicateName {
                kind: "form element",
                ..
            })
        ));
        assert!(model.catalog("С").unwrap().forms.is_empty());
    }

    #[test]
    fn object_module_set_and_get() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "").unwrap();
        model.add_document("Д", "").unwrap();
        let catalog = ObjectRef::catalog("С");
        let document = ObjectRef::document("Д");
        assert_eq!(model.module(&catalog).unwrap(), "");
        model
            .set_module(&catalog, "Процедура А()\nКонецПроцедуры")
            .unwrap();
        assert_eq!(
            model.module(&catalog).unwrap(),
            "Процедура А()\nКонецПроцедуры"
        );
        model.set_module(&document, "&НаСервере").unwrap();
        assert_eq!(model.module(&document).unwrap(), "&НаСервере");
        // Empty string means "no module".
        model.set_module(&catalog, "").unwrap();
        assert_eq!(model.module(&catalog).unwrap(), "");
        assert!(matches!(
            model.set_module(&ObjectRef::catalog("Нет"), "x"),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn form_module_set() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "").unwrap();
        let object = ObjectRef::catalog("С");
        model
            .add_form(&object, FormDef::new("Ф", "", FormKind::Item))
            .unwrap();
        model
            .set_form_module(&object, "Ф", "&НаКлиенте\nПроцедура Тест()\nКонецПроцедуры")
            .unwrap();
        assert_eq!(
            model.catalog("С").unwrap().forms[0].module,
            "&НаКлиенте\nПроцедура Тест()\nКонецПроцедуры"
        );
        assert!(matches!(
            model.set_form_module(&object, "Нет", "x"),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn forms_and_modules_save_load_round_trip() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "Син").unwrap();
        let catalog = ObjectRef::catalog("С");
        model
            .set_module(&catalog, "Модуль \\ объекта\nстрока 2")
            .unwrap();
        let mut form = FormDef::new(
            "Форма\nСписка",
            "Спи\\сок",
            FormKind::Other("Списковая".into()),
        );
        form.module = "&НаСервере\nПроцедура А()\nКонецПроцедуры".into();
        form.elements.push(FormElementDef {
            name: "Таблица".into(),
            kind: "table".into(),
            data_path: Some("Список".into()),
            title: Some("Товары \"кавычки\"".into()),
        });
        model.add_form(&catalog, form).unwrap();
        model.add_document("Д", "").unwrap();
        let document = ObjectRef::document("Д");
        model
            .set_module(&document, "Модуль документа")
            .unwrap();
        model
            .add_form(&document, FormDef::new("ФормаДокумента", "", FormKind::Item))
            .unwrap();

        let text = model.save_to_str();
        let loaded = ConfigModel::load_from_str(&text).unwrap();
        assert_eq!(loaded, model);
        // Escapes keep multi-line values on one line.
        assert!(
            text.contains("module Модуль \\\\ объекта\\nстрока 2"),
            "{}",
            text
        );
        assert!(text.contains("kind other Списковая"), "{}", text);
    }

    #[test]
    fn form_kind_other_round_trips() {
        let kinds = [
            FormKind::Item,
            FormKind::List,
            FormKind::Choice,
            FormKind::Other("Списковая".into()),
            FormKind::Other(String::new()),
        ];
        for kind in kinds {
            let mut model = ConfigModel::default();
            model.add_catalog("С", "").unwrap();
            model
                .add_form(&ObjectRef::catalog("С"), FormDef::new("Ф", "", kind))
                .unwrap();
            let loaded = ConfigModel::load_from_str(&model.save_to_str()).unwrap();
            assert_eq!(loaded, model);
        }
    }

    #[test]
    fn form_attributes_and_commands_round_trip() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "С").unwrap();
        let object = ObjectRef::catalog("С");
        let mut form = FormDef::new("ФормаЭлемента", "Форма элемента", FormKind::Item);
        form.attributes.push(FormAttrDef {
            name: "Объект".into(),
            title: "Объект".into(),
            ty_hint: Some("СправочникСсылка.С".into()),
            main: true,
        });
        form.attributes.push(FormAttrDef::new("Заголовок", "Заголовок"));
        form.commands.push(FormCommandDef {
            name: "Записать".into(),
            title: "Записать".into(),
            action: Some("ЗаписатьОбработка".into()),
        });
        form.commands.push(FormCommandDef::new("Закрыть", "Закрыть"));
        form.elements.push(FormElementDef {
            name: "ПолеЗаголовок".into(),
            kind: "field".into(),
            data_path: Some("Заголовок".into()),
            title: Some("Заголовок".into()),
        });
        model.add_form(&object, form).unwrap();

        let text = model.save_to_str();
        assert!(text.contains("form_attribute Объект"), "{}", text);
        assert!(text.contains("type_hint СправочникСсылка.С"), "{}", text);
        assert!(text.contains("main true"), "{}", text);
        assert!(text.contains("form_command Записать"), "{}", text);
        assert!(text.contains("action ЗаписатьОбработка"), "{}", text);
        let loaded = ConfigModel::load_from_str(&text).unwrap();
        assert_eq!(loaded, model);
        let form = &loaded.catalog("С").unwrap().forms[0];
        assert_eq!(form.attributes.len(), 2);
        assert_eq!(form.attributes[0].ty_hint.as_deref(), Some("СправочникСсылка.С"));
        assert!(form.attributes[0].main);
        assert_eq!(form.commands.len(), 2);
        assert_eq!(form.commands[0].action.as_deref(), Some("ЗаписатьОбработка"));
    }

    #[test]
    fn form_attribute_and_command_editing_validates_names() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "").unwrap();
        let object = ObjectRef::catalog("С");
        model
            .add_form(&object, FormDef::new("Ф", "", FormKind::Item))
            .unwrap();
        model
            .add_form_attribute(&object, "Ф", FormAttrDef::new("Объект", "Объект"))
            .unwrap();
        assert!(model
            .add_form_attribute(&object, "Ф", FormAttrDef::new("Объект", "Дубль"))
            .is_err());
        assert!(model
            .add_form_attribute(&object, "Ф", FormAttrDef::new("  ", "Пусто"))
            .is_err());
        model
            .set_form_attribute_title(&object, "Ф", "Объект", "Данные")
            .unwrap();
        model
            .set_form_attribute_type_hint(&object, "Ф", "Объект", Some("Строка".into()))
            .unwrap();
        model
            .set_form_attribute_main(&object, "Ф", "Объект", true)
            .unwrap();
        model
            .rename_form_attribute(&object, "Ф", "Объект", "Данные")
            .unwrap();
        assert!(model
            .rename_form_attribute(&object, "Ф", "Данные", "Данные")
            .is_ok());
        assert!(model
            .set_form_attributes(
                &object,
                "Ф",
                vec![
                    FormAttrDef::new("А", "А"),
                    FormAttrDef::new("А", "Б"),
                ]
            )
            .is_err());
        let form = &model.catalog("С").unwrap().forms[0];
        assert_eq!(form.attributes.len(), 1);
        assert_eq!(form.attributes[0].name, "Данные");
        assert_eq!(form.attributes[0].title, "Данные");
        assert_eq!(form.attributes[0].ty_hint.as_deref(), Some("Строка"));
        assert!(form.attributes[0].main);

        model
            .add_form_command(&object, "Ф", FormCommandDef::new("Записать", "Записать"))
            .unwrap();
        assert!(model
            .add_form_command(&object, "Ф", FormCommandDef::new("Записать", "Дубль"))
            .is_err());
        model
            .set_form_command_title(&object, "Ф", "Записать", "Сохранить")
            .unwrap();
        model
            .set_form_command_action(&object, "Ф", "Записать", Some("Обработка".into()))
            .unwrap();
        model
            .rename_form_command(&object, "Ф", "Записать", "Сохранить")
            .unwrap();
        assert!(model
            .set_form_commands(
                &object,
                "Ф",
                vec![
                    FormCommandDef::new("К", "К"),
                    FormCommandDef::new("К", "К2"),
                ]
            )
            .is_err());
        model
            .remove_form_command(&object, "Ф", "Сохранить")
            .unwrap();
        model.remove_form_attribute(&object, "Ф", "Данные").unwrap();
        let form = &model.catalog("С").unwrap().forms[0];
        assert!(form.attributes.is_empty());
        assert!(form.commands.is_empty());
    }

    #[test]
    fn load_rejects_malformed_form_attribute_and_command_lines() {
        let err = ConfigModel::load_from_str(
            "remove1c-config 1\ncatalog А\n  form Ф\n    form_attribute Р\n    form_attribute Р\n",
        )
        .unwrap_err();
        assert!(err.contains("line 5"), "{}", err);
        assert!(err.contains("duplicate form attribute"), "{}", err);

        let err = ConfigModel::load_from_str(
            "remove1c-config 1\ncatalog А\n  form Ф\n    form_command К\n    form_command К\n",
        )
        .unwrap_err();
        assert!(err.contains("line 5"), "{}", err);
        assert!(err.contains("duplicate form command"), "{}", err);

        let err = ConfigModel::load_from_str(
            "remove1c-config 1\ncatalog А\n  form_attribute Р\n",
        )
        .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("only allowed inside a form"), "{}", err);

        let err = ConfigModel::load_from_str(
            "remove1c-config 1\ncatalog А\n  form Ф\n    form_attribute Р\n      main да\n",
        )
        .unwrap_err();
        assert!(err.contains("line 5"), "{}", err);
        assert!(err.contains("true or false"), "{}", err);
    }

    #[test]
    fn attribute_line_inside_form_is_rejected() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "").unwrap();
        model
            .add_form(&ObjectRef::catalog("С"), FormDef::new("Ф", "", FormKind::Item))
            .unwrap();
        assert!(ConfigModel::load_from_str(
            "remove1c-config 1\ncatalog С\n  form Ф\n    attribute Р\n"
        )
        .is_err());
        // The model's form attributes are independent from object attributes.
        assert!(model.catalog("С").unwrap().attributes.is_empty());
    }

    #[test]
    fn old_format_without_forms_and_modules_still_loads() {
        let text = "remove1c-config 1\nname Учёт\nsynonym Учёт\ncatalog А\n  synonym А\n  attribute Б\n    synonym Б\n    type string\n    required false\ndocument Д\n  synonym Д\n  posting true\n";
        let model = ConfigModel::load_from_str(text).unwrap();
        assert_eq!(model.name, "Учёт");
        assert_eq!(model.catalogs.len(), 1);
        assert!(model.catalogs[0].module.is_empty());
        assert!(model.catalogs[0].forms.is_empty());
        assert!(model.documents[0].module.is_empty());
        assert!(model.documents[0].forms.is_empty());
    }

    #[test]
    fn load_rejects_malformed_form_lines_with_line_number() {
        let err = ConfigModel::load_from_str("remove1c-config 1\ncatalog А\n  form \n").unwrap_err();
        assert!(err.contains("line 3"), "{}", err);

        let err =
            ConfigModel::load_from_str("remove1c-config 1\ncatalog А\n  element Б\n").unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("form"), "{}", err);

        let err =
            ConfigModel::load_from_str("remove1c-config 1\ncatalog А\n  form Ф\n  form Ф\n")
                .unwrap_err();
        assert!(err.contains("line 4"), "{}", err);
        assert!(err.contains("duplicate form"), "{}", err);

        let err = ConfigModel::load_from_str(
            "remove1c-config 1\ncatalog А\n  form Ф\n    kind неведомый\n",
        )
        .unwrap_err();
        assert!(err.contains("line 4"), "{}", err);
        assert!(err.contains("unknown form kind"), "{}", err);

        let err = ConfigModel::load_from_str(
            "remove1c-config 1\ncatalog А\n  form Ф\n    element Э\n    element Э\n",
        )
        .unwrap_err();
        assert!(err.contains("line 5"), "{}", err);
        assert!(err.contains("duplicate form element"), "{}", err);

        let err = ConfigModel::load_from_str(
            "remove1c-config 1\ncatalog А\n  form Ф\n    element Э\n      data_path x\n      module y\n",
        )
        .unwrap_err();
        assert!(err.contains("line 6"), "{}", err);

        let err =
            ConfigModel::load_from_str("remove1c-config 1\ncatalog А\n  module bad\\q\n").unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("invalid escape"), "{}", err);
    }

    #[test]
    fn from_configuration_imports_forms_and_modules() {
        let model = ConfigModel::from_configuration(&demo_configuration());
        let catalog = model.catalog("Номенклатура").unwrap();
        assert_eq!(catalog.forms.len(), 2);
        assert_eq!(catalog.forms[0].name, "ФормаСписка");
        assert_eq!(catalog.forms[0].kind, FormKind::List);
        assert_eq!(catalog.forms[1].kind, FormKind::Item);
        // meta::FormMeta carries no synonym/module/elements.
        assert!(catalog.forms[0].synonym.is_empty());
        assert!(catalog.forms[0].module.is_empty());
        assert!(catalog.forms[0].elements.is_empty());
        let document = model.document("Заказы").unwrap();
        assert_eq!(document.forms.len(), 2);
        assert_eq!(document.forms[1].name, "ФормаДокумента");
        assert_eq!(document.forms[1].kind, FormKind::Item);
    }

    #[test]
    fn from_configuration_imports_form_layout_attributes_commands_and_elements() {
        let layout_text = r##"{4,
            {50,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,1,{1,0},0,0,1,1,1,0,1,0,{0,1,0},{0},1,
                {37,{1,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,1,"ПолеЗаголовок",0,0,
                    {1,1,{"ru","Заголовок формы"}},{1,0},{Path,"Заголовок"},0}},
            "",
            {4,2,
                {9,{1},0,"Объект",{1,1,{"ru","Объект"}},{"Pattern",{"S"}},
                    {0,0},{0,0},{0,0},{0,0},1,0,0,0,{0,0},{0,0}},
                {9,{2},0,"Заголовок",{1,1,{"ru","Заголовок"}},{"Pattern",{"S"}},
                    {0,0},{0,0},{0,0},{0,0},0,0,0,0,{0,0},{0,0}}},
            {0,0},
            {0,2,
                {9,{6,409b9a53-7f7e-4178-86c1-33176c7c7a7a},"Записать",{1,1,{"ru","Записать"}},
                    {1,0},{0,0},{0,0,0},0,"ОбработчикЗаписи",0,0,{0,0},1},
                {9,7,"Закрыть",{1,1,{"ru","Закрыть"}},{1,0},{0,0},{0,0,0},0,"",0,0,{0,0},1}},
            0,0,0,0}"##;
        let layout = crate::meta::form_layout::parse_form_layout_text(layout_text).unwrap();
        assert_eq!(layout.attributes.len(), 2);
        let mut config = demo_configuration();
        let catalog = config
            .objects
            .iter_mut()
            .find(|object| object.kind == ObjectKind::Catalog)
            .expect("demo catalog");
        catalog.forms = vec![meta::FormMeta {
            name: "ФормаЭлемента".into(),
            kind: meta::FormKind::Item,
            module: String::new(),
            layout: Some(layout.clone()),
        }];

        let model = ConfigModel::from_configuration(&config);
        let form = model
            .catalog("Номенклатура")
            .unwrap()
            .forms
            .iter()
            .find(|form| form.name == "ФормаЭлемента")
            .expect("imported form");
        assert_eq!(form.attributes.len(), 2);
        assert_eq!(form.attributes[0].name, "Объект");
        assert_eq!(form.attributes[0].title, "Объект");
        assert_eq!(form.attributes[0].ty_hint.as_deref(), Some("String"));
        assert!(form.attributes[0].main);
        assert_eq!(form.attributes[1].name, "Заголовок");
        assert!(!form.attributes[1].main);
        assert_eq!(form.commands.len(), 2);
        assert_eq!(form.commands[0].name, "Записать");
        assert_eq!(form.commands[0].action.as_deref(), Some("ОбработчикЗаписи"));
        assert_eq!(form.commands[1].name, "Закрыть");
        assert_eq!(form.commands[1].action, None);
        assert_eq!(form.elements.len(), 1);
        assert_eq!(form.elements[0].name, "ПолеЗаголовок");
        assert_eq!(form.elements[0].kind, "field");
        assert_eq!(form.elements[0].title.as_deref(), Some("Заголовок формы"));
        assert_eq!(form.elements[0].data_path.as_deref(), Some("Заголовок"));

        // The unchanged imported form keeps its original layout on export.
        let exported = model.to_configuration();
        let exported_form = exported
            .object("Номенклатура")
            .unwrap()
            .forms
            .iter()
            .find(|form| form.name == "ФормаЭлемента")
            .unwrap();
        assert_eq!(exported_form.layout.as_ref(), Some(&layout));

        // Project text format keeps the imported form layout data.
        let loaded = ConfigModel::load_from_str(&model.save_to_str()).unwrap();
        assert_eq!(loaded, model);
    }

    #[test]
    fn to_configuration_exports_forms_modules_and_other_kind() {
        let mut model = ConfigModel::default();
        model.add_catalog("С", "").unwrap();
        let catalog = ObjectRef::catalog("С");
        model.set_module(&catalog, "Модуль объекта").unwrap();
        model
            .add_form(&catalog, FormDef::new("Ф1", "", FormKind::List))
            .unwrap();
        model
            .add_form(&catalog, FormDef::new("Ф2", "", FormKind::Choice))
            .unwrap();
        model
            .add_form(
                &catalog,
                FormDef::new("Ф3", "", FormKind::Other("Списковая форма".into())),
            )
            .unwrap();
        model
            .add_form(
                &catalog,
                FormDef::new("Ф4", "", FormKind::Other("что-то".into())),
            )
            .unwrap();
        let config = model.to_configuration();
        let object = config.object("С").unwrap();
        assert_eq!(object.module, "Модуль объекта");
        assert_eq!(object.forms.len(), 4);
        assert_eq!(object.forms[0].kind, meta::FormKind::List);
        assert_eq!(object.forms[1].kind, meta::FormKind::Choice);
        assert_eq!(object.forms[2].kind, meta::FormKind::List);
        assert_eq!(object.forms[3].kind, meta::FormKind::Item);
    }

    #[test]
    fn example_project_file_loads() {
        let text = include_str!("../../examples/gui_project.txt");
        let model = ConfigModel::load_from_str(text).unwrap();
        assert_eq!(model.name, "Учёт");
        assert_eq!(model.catalogs.len(), 1);
        assert_eq!(model.catalogs[0].name, "Номенклатура");
        assert_eq!(model.catalogs[0].attributes[0].ty, TypeDef::String);
        assert_eq!(model.documents.len(), 1);
        let document = &model.documents[0];
        assert_eq!(document.name, "Заказы");
        assert!(document.posting);
        assert_eq!(document.tabular_sections.len(), 1);
        assert_eq!(
            document.tabular_sections[0].attributes[0].ty,
            TypeDef::Ref {
                to: "Номенклатура".into()
            }
        );
        // Re-saving and loading keeps the example stable.
        let again = ConfigModel::load_from_str(&model.save_to_str()).unwrap();
        assert_eq!(again, model);
    }

    // ---- registers --------------------------------------------------------

    fn register_model() -> ConfigModel {
        let mut model = ConfigModel::new("Регистры", "Регистры");
        model
            .add_accumulation_register("ОстаткиТоваров", "Остатки товаров", AccKind::Balances)
            .unwrap();
        model
            .add_information_register("КурсыВалют", "Курсы валют", true)
            .unwrap();
        model
    }

    #[test]
    fn accumulation_register_add_remove_rename() {
        let mut model = ConfigModel::default();
        model
            .add_accumulation_register("Остатки", "Остатки", AccKind::Balances)
            .unwrap();
        assert!(model.accumulation_register("Остатки").is_some());
        assert!(matches!(
            model.add_accumulation_register("Остатки", "", AccKind::Turnovers),
            Err(ModelError::DuplicateName {
                kind: "accumulation register",
                ..
            })
        ));
        // Accumulation and information registers are separate collections.
        model.add_information_register("Остатки", "", false).unwrap();

        model
            .set_accumulation_register_kind("Остатки", AccKind::Turnovers)
            .unwrap();
        assert_eq!(
            model.accumulation_register("Остатки").unwrap().kind,
            AccKind::Turnovers
        );

        model.add_accumulation_register("Другое", "", AccKind::Balances).unwrap();
        assert!(matches!(
            model.rename_accumulation_register("Остатки", "Другое"),
            Err(ModelError::DuplicateName {
                kind: "accumulation register",
                ..
            })
        ));
        model
            .rename_accumulation_register("Остатки", "Остатки2")
            .unwrap();
        assert!(model.accumulation_register("Остатки").is_none());
        assert!(model.accumulation_register("Остатки2").is_some());
        model.remove_accumulation_register("Остатки2").unwrap();
        assert!(matches!(
            model.remove_accumulation_register("Остатки2"),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn information_register_add_remove_rename_and_periodic() {
        let mut model = ConfigModel::default();
        model.add_information_register("Курсы", "Курсы", false).unwrap();
        assert!(!model.information_register("Курсы").unwrap().periodic);
        model.set_information_register_periodic("Курсы", true).unwrap();
        assert!(model.information_register("Курсы").unwrap().periodic);

        model.add_information_register("Прочее", "", false).unwrap();
        assert!(matches!(
            model.rename_information_register("Курсы", "Прочее"),
            Err(ModelError::DuplicateName {
                kind: "information register",
                ..
            })
        ));
        model.rename_information_register("Курсы", "Курсы2").unwrap();
        assert!(model.information_register("Курсы2").is_some());
        model.remove_information_register("Курсы2").unwrap();
        assert!(matches!(
            model.set_information_register_periodic("Курсы2", false),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn register_empty_and_duplicate_names_are_rejected() {
        let mut model = ConfigModel::default();
        assert!(matches!(
            model.add_accumulation_register("  ", "", AccKind::Balances),
            Err(ModelError::EmptyName)
        ));
        assert!(matches!(
            model.add_information_register("", "", false),
            Err(ModelError::EmptyName)
        ));

        model.add_accumulation_register("Р", "", AccKind::Balances).unwrap();
        assert!(matches!(
            model.rename_accumulation_register("Р", "   "),
            Err(ModelError::EmptyName)
        ));
        assert!(matches!(
            model.add_register_dimension(
                &RegisterRef::accumulation("Р"),
                AttrDef::new("", "", TypeDef::String)
            ),
            Err(ModelError::EmptyName)
        ));
    }

    #[test]
    fn register_dimension_editing() {
        let mut model = ConfigModel::default();
        model
            .add_accumulation_register("Остатки", "Остатки", AccKind::Balances)
            .unwrap();
        let register = RegisterRef::accumulation("Остатки");
        model
            .add_register_dimension(&register, AttrDef::new("Склад", "", TypeDef::String))
            .unwrap();
        model
            .add_register_dimension(&register, AttrDef::new("Дата", "", TypeDef::Date))
            .unwrap();
        assert!(matches!(
            model.add_register_dimension(&register, AttrDef::new("Склад", "", TypeDef::String)),
            Err(ModelError::DuplicateName {
                kind: "dimension",
                ..
            })
        ));

        model
            .rename_register_dimension(&register, "Дата", "Период")
            .unwrap();
        model
            .set_register_dimension_type(
                &register,
                "Период",
                TypeDef::Number {
                    precision: 8,
                    scale: 0,
                },
            )
            .unwrap();
        model.remove_register_dimension(&register, "Склад").unwrap();

        let register = model.accumulation_register("Остатки").unwrap();
        assert_eq!(register.dimensions.len(), 1);
        assert_eq!(register.dimensions[0].name, "Период");
        assert_eq!(
            register.dimensions[0].ty,
            TypeDef::Number {
                precision: 8,
                scale: 0
            }
        );
        assert!(matches!(
            model.remove_register_dimension(&RegisterRef::accumulation("Остатки"), "Нет"),
            Err(ModelError::NotFound { .. })
        ));
    }

    #[test]
    fn register_resource_editing_and_cross_collection_uniqueness() {
        let mut model = ConfigModel::default();
        model.add_information_register("Курсы", "", false).unwrap();
        let register = RegisterRef::information("Курсы");
        model
            .add_register_dimension(&register, AttrDef::new("Количество", "", TypeDef::String))
            .unwrap();
        // Dimensions and resources share the register field namespace.
        assert!(matches!(
            model.add_register_resource(&register, AttrDef::new("Количество", "", TypeDef::String)),
            Err(ModelError::DuplicateName {
                kind: "resource",
                ..
            })
        ));
        model
            .add_register_resource(
                &register,
                AttrDef::new("Сумма", "", TypeDef::Number {
                    precision: 15,
                    scale: 2,
                }),
            )
            .unwrap();
        model
            .set_register_resource_type(
                &register,
                "Сумма",
                TypeDef::Number {
                    precision: 10,
                    scale: 4,
                },
            )
            .unwrap();
        model
            .rename_register_resource(&register, "Сумма", "Итого")
            .unwrap();
        assert!(matches!(
            model.add_register_dimension(&register, AttrDef::new("Итого", "", TypeDef::String)),
            Err(ModelError::DuplicateName {
                kind: "dimension",
                ..
            })
        ));
        model.remove_register_resource(&register, "Итого").unwrap();
        let register = model.information_register("Курсы").unwrap();
        assert_eq!(register.resources.len(), 0);
        assert_eq!(register.dimensions.len(), 1);
    }

    #[test]
    fn register_rename_updates_ref_types() {
        let mut model = ConfigModel::default();
        model.add_catalog("Номенклатура", "").unwrap();
        model
            .add_accumulation_register("Остатки", "", AccKind::Balances)
            .unwrap();
        let register = RegisterRef::accumulation("Остатки");
        model
            .add_register_dimension(
                &register,
                AttrDef::new("Товар", "", TypeDef::Ref {
                    to: "Номенклатура".into(),
                }),
            )
            .unwrap();
        model
            .add_register_resource(
                &register,
                AttrDef::new("Регистр", "", TypeDef::Ref {
                    to: "Остатки".into(),
                }),
            )
            .unwrap();

        model.rename_catalog("Номенклатура", "Товары").unwrap();
        model.rename_accumulation_register("Остатки", "Движения").unwrap();

        let register = model.accumulation_register("Движения").unwrap();
        assert_eq!(
            register.dimensions[0].ty,
            TypeDef::Ref {
                to: "Товары".into()
            }
        );
        assert_eq!(
            register.resources[0].ty,
            TypeDef::Ref {
                to: "Движения".into()
            }
        );
    }

    #[test]
    fn registers_are_imported_from_configuration() {
        let model = ConfigModel::from_configuration(&demo_configuration());
        let register = model.accumulation_register("ОстаткиТоваров").unwrap();
        assert_eq!(register.synonym, "Остатки товаров");
        // No accumulation kind in `meta`, so it defaults to balances.
        assert_eq!(register.kind, AccKind::Balances);
        assert_eq!(register.dimensions.len(), 1);
        assert_eq!(register.dimensions[0].name, "Номенклатура");
        assert_eq!(register.resources.len(), 1);
        assert_eq!(register.resources[0].name, "Количество");

        let config = meta::Configuration {
            objects: vec![crate::meta::demo::demo_information_register()],
            templates: Vec::new(),
            ..demo_configuration()
        };
        let model = ConfigModel::from_configuration(&config);
        let register = model.information_register("КурсыВалют").unwrap();
        assert!(register.periodic);
        assert_eq!(register.dimensions.len(), 1);
        assert_eq!(register.dimensions[0].name, "Валюта");
        assert_eq!(register.resources.len(), 2);
    }

    #[test]
    fn registers_export_to_configuration_with_roles() {
        let mut model = ConfigModel::default();
        model
            .add_information_register("Курсы", "Курсы", true)
            .unwrap();
        let register = RegisterRef::information("Курсы");
        model
            .add_register_dimension(&register, AttrDef::new("Валюта", "", TypeDef::String))
            .unwrap();
        model
            .add_register_resource(
                &register,
                AttrDef::new("Курс", "", TypeDef::Number {
                    precision: 10,
                    scale: 4,
                }),
            )
            .unwrap();

        let config = model.to_configuration();
        let object = config.object("Курсы").unwrap();
        assert_eq!(object.kind, ObjectKind::InformationRegister);
        assert!(object.periodic);
        assert_eq!(object.attributes[0].role, meta::AttributeRole::Dimension);
        assert_eq!(object.attributes[1].role, meta::AttributeRole::Resource);

        let restored = ConfigModel::from_configuration(&config);
        let register = restored.information_register("Курсы").unwrap();
        assert_eq!(register.dimensions[0].name, "Валюта");
        assert_eq!(register.resources[0].name, "Курс");
        assert!(register.periodic);
    }

    #[test]
    fn registers_save_load_round_trip() {
        let mut model = register_model();
        let accumulation = RegisterRef::accumulation("ОстаткиТоваров");
        model
            .add_register_dimension(
                &accumulation,
                AttrDef::new("Склад", "Склад", TypeDef::Ref {
                    to: "Склады".into(),
                }),
            )
            .unwrap();
        model
            .add_register_dimension(
                &accumulation,
                AttrDef::new("Товар\n2", "Товар 2", TypeDef::String),
            )
            .unwrap();
        model
            .add_register_resource(
                &accumulation,
                AttrDef::new("Количество", "Кол-во", TypeDef::Number {
                    precision: 15,
                    scale: 3,
                }),
            )
            .unwrap();
        model
            .set_accumulation_register_kind("ОстаткиТоваров", AccKind::Turnovers)
            .unwrap();

        let information = RegisterRef::information("КурсыВалют");
        model
            .add_register_dimension(&information, AttrDef::new("Валюта", "", TypeDef::String))
            .unwrap();
        model
            .add_register_resource(
                &information,
                AttrDef::new("Курс", "", TypeDef::Number {
                    precision: 10,
                    scale: 4,
                }),
            )
            .unwrap();

        let text = model.save_to_str();
        assert!(text.contains("accumulation_register ОстаткиТоваров"), "{}", text);
        assert!(text.contains("kind turnovers"), "{}", text);
        assert!(text.contains("information_register КурсыВалют"), "{}", text);
        assert!(text.contains("periodic true"), "{}", text);
        assert!(text.contains("dimension Товар\\n2"), "{}", text);
        assert!(text.contains("resource Количество"), "{}", text);

        let loaded = ConfigModel::load_from_str(&text).unwrap();
        assert_eq!(loaded, model);
    }

    #[test]
    fn old_format_without_registers_still_loads() {
        let text = "remove1c-config 1\nname Учёт\nsynonym Учёт\ncatalog А\n  synonym А\n";
        let model = ConfigModel::load_from_str(text).unwrap();
        assert!(model.accumulation_registers.is_empty());
        assert!(model.information_registers.is_empty());
        assert_eq!(model.catalogs.len(), 1);
    }

    #[test]
    fn load_rejects_malformed_register_lines() {
        let err = ConfigModel::load_from_str("remove1c-config 1\naccumulation_register \n").unwrap_err();
        assert!(err.contains("line 2"), "{}", err);

        let err = ConfigModel::load_from_str(
            "remove1c-config 1\naccumulation_register Р\naccumulation_register Р\n",
        )
        .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("duplicate accumulation register"), "{}", err);

        let err = ConfigModel::load_from_str(
            "remove1c-config 1\naccumulation_register Р\n  kind неизвестно\n",
        )
        .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("unknown accumulation register kind"), "{}", err);

        let err = ConfigModel::load_from_str(
            "remove1c-config 1\ninformation_register И\n  kind balances\n",
        )
        .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);

        let err = ConfigModel::load_from_str(
            "remove1c-config 1\naccumulation_register Р\n  dimension Д\n  resource Д\n",
        )
        .unwrap_err();
        assert!(err.contains("line 4"), "{}", err);
        assert!(err.contains("duplicate resource"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 1\n  dimension Д\n").unwrap_err();
        assert!(err.contains("line 2"), "{}", err);

        let err =
            ConfigModel::load_from_str("remove1c-config 1\ncatalog А\n  periodic true\n").unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
    }

    #[test]
    fn registers_round_trip_through_meta_configuration() {
        let mut model = ConfigModel::from_configuration(&demo_configuration());
        let mut restored = ConfigModel::from_configuration(&model.to_configuration());
        // Source snapshots reflect exact original lengths; compare the editable model.
        model.source_objects.clear();
        restored.source_objects.clear();
        assert_eq!(restored, model);
    }

    fn roles_sample_model() -> ConfigModel {
        let mut model = ConfigModel::new("Роли и пользователи", "Роли и пользователи");
        model.add_catalog("Мой справочник", "Мой справочник").unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        model.add_role("Бухгалтер").unwrap();
        model.grant_role_right("Бухгалтер", "Мой справочник", Right::Read).unwrap();
        model.grant_role_right("Бухгалтер", "Мой справочник", Right::Update).unwrap();
        model.grant_role_right("бухгалтер", "Мой справочник", Right::Read).unwrap();
        model.grant_role_right("Бухгалтер", "Заказы", Right::Insert).unwrap();
        model.grant_role_right("Бухгалтер", "Заказы", Right::Post).unwrap();
        model.grant_role_global("Бухгалтер", Right::Read).unwrap();
        model.add_role("Полные права").unwrap();
        model
            .add_user(
                UserDef::new("Иванов")
                    .with_full_name("Иван Иванов")
                    .with_role("бухгалтер")
                    .with_role("Бухгалтер"),
            )
            .unwrap();
        model
            .add_user(
                UserDef::new("Петров")
                    .with_full_name("Петров Пётр")
                    .with_role("полные права")
                    .disabled(),
            )
            .unwrap();
        model
    }

    #[test]
    fn roles_and_users_round_trip_through_text_format() {
        let model = roles_sample_model();
        // Duplicate grants are stored once, sorted by Right order.
        let accountant = model.role("БУХГАЛТЕР").unwrap();
        assert_eq!(
            accountant.objects.get("Мой справочник"),
            Some(&vec![Right::Read, Right::Update])
        );
        assert_eq!(
            accountant.objects.get("Заказы"),
            Some(&vec![Right::Insert, Right::Post])
        );
        assert_eq!(accountant.global, vec![Right::Read]);
        assert!(model.role("Полные права").unwrap().global.contains(&Right::Administration));
        // User roles are canonicalized and deduplicated.
        assert_eq!(
            model.user("иванов").unwrap().roles,
            vec!["Бухгалтер".to_string()]
        );
        assert!(model.user("Петров").unwrap().disabled);
        // `to_rights_user` keeps the disabled flag.
        assert!(model.user("Петров").unwrap().to_rights_user().disabled);

        let text = model.save_to_str();
        assert!(text.contains("role Бухгалтер\n"), "{}", text);
        assert!(text.contains("  grant Мой справочник Read\n"), "{}", text);
        assert!(text.contains("  grant Мой справочник Update\n"), "{}", text);
        assert!(text.contains("  global Read\n"), "{}", text);
        assert!(text.contains("role Полные права\n"), "{}", text);
        assert!(text.contains("  global Administration\n"), "{}", text);
        assert!(text.contains("user Иванов\n"), "{}", text);
        assert!(text.contains("  role Бухгалтер\n"), "{}", text);
        assert!(text.contains("  disabled true\n"), "{}", text);

        let parsed = ConfigModel::load_from_str(&text).expect("parse roles/users");
        assert_eq!(parsed, model);
        assert_eq!(parsed.save_to_str(), text);
    }

    #[test]
    fn role_and_user_text_parse_errors_have_line_numbers() {
        let err = ConfigModel::load_from_str(
            "remove1c-config 1\nrole Р\n  grant Объект НеизвестноеПраво\n",
        )
        .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("unknown right"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 1\n  grant Объект Read\n")
            .unwrap_err();
        assert!(err.contains("line 2"), "{}", err);
        assert!(err.contains("only allowed inside a role"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 1\nuser У\n  grant Объект Read\n")
            .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("only allowed inside a role"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 1\nrole Р\n  full_name Имя\n")
            .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("only allowed inside a user"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 1\nrole Р\n  disabled maybe\n")
            .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 1\nuser У\n  disabled 1\n")
            .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 1\nrole Р\nrole р\n").unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("duplicate role"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 1\nuser У\nuser у\n").unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("duplicate user"), "{}", err);

        let err = ConfigModel::load_from_str("remove1c-config 1\nrole Р\n  global Нет\n")
            .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("unknown right"), "{}", err);

        // Escapes in role, object and user names round-trip.
        let mut model = ConfigModel::new("T", "T");
        model.add_role("Роль\\с\nпереносом").unwrap();
        model.grant_role_right("Роль\\с\nпереносом", "Объект \\ с пробелом", Right::Read)
            .unwrap();
        model
            .add_user(
                UserDef::new("Пользователь\\1")
                    .with_full_name("Фамилия\nИмя")
                    .with_role("Роль\\с\nпереносом"),
            )
            .unwrap();
        let text = model.save_to_str();
        assert_eq!(ConfigModel::load_from_str(&text).unwrap(), model);

        // Root role blocks remain available after a user block.
        let text = "remove1c-config 1\nuser У\n  role Р\nrole Р\n  grant Объект Read\n";
        let parsed = ConfigModel::load_from_str(text).unwrap();
        assert_eq!(parsed.users[0].roles, vec!["Р".to_string()]);
        assert_eq!(parsed.roles[0].name, "Р");
        assert!(parsed.roles[0].has_object_right("Объект", Right::Read));
    }

    #[test]
    fn roles_and_users_editing_api() {
        let mut model = ConfigModel::new("Тест", "Тест");
        model.add_catalog("Товары", "Товары").unwrap();

        model.add_role("Кладовщик").unwrap();
        assert_eq!(
            model.add_role("кладовщик"),
            Err(ModelError::DuplicateName {
                kind: "role",
                name: "кладовщик".into()
            })
        );
        assert_eq!(model.add_role("  "), Err(ModelError::EmptyName));
        assert!(matches!(
            model.add_role("Администратор"),
            Ok(())
        ));
        assert_eq!(
            model.role("администратор").unwrap().global,
            vec![Right::Administration]
        );

        // Unknown role errors.
        assert!(matches!(
            model.grant_role_right("Нет", "Товары", Right::Read),
            Err(ModelError::NotFound { kind: "role", .. })
        ));
        assert!(matches!(
            model.revoke_role_right("Нет", "Товары", Right::Read),
            Err(ModelError::NotFound { kind: "role", .. })
        ));
        assert!(matches!(
            model.grant_role_global("Нет", Right::Read),
            Err(ModelError::NotFound { kind: "role", .. })
        ));
        assert!(matches!(
            model.revoke_role_global("Нет", Right::Read),
            Err(ModelError::NotFound { kind: "role", .. })
        ));

        // Rights are sorted and deduplicated.
        model.grant_role_right("Кладовщик", "Товары", Right::Delete).unwrap();
        model.grant_role_right("кладовщик", "товары", Right::Read).unwrap();
        model.grant_role_right("Кладовщик", "Товары", Right::Delete).unwrap();
        assert_eq!(
            model.role("кладовщик").unwrap().objects.get("Товары"),
            Some(&vec![Right::Read, Right::Delete])
        );
        assert!(model.role("Кладовщик").unwrap().has_object_right("товары", Right::Read));
        assert!(!model.role("Кладовщик").unwrap().has_object_right("товары", Right::Insert));
        // Case-insensitive revoke of the object name.
        assert_eq!(
            model.revoke_role_right("Кладовщик", "ТОВАРЫ", Right::Delete),
            Ok(true)
        );
        assert_eq!(
            model.revoke_role_right("Кладовщик", "Товары", Right::Delete),
            Ok(false)
        );
        model.grant_role_global("Кладовщик", Right::Post).unwrap();
        model.grant_role_global("Кладовщик", Right::Post).unwrap();
        assert_eq!(model.role("Кладовщик").unwrap().global, vec![Right::Post]);
        assert_eq!(
            model.revoke_role_global("Кладовщик", Right::Post),
            Ok(true)
        );
        assert_eq!(
            model.revoke_role_global("Кладовщик", Right::Post),
            Ok(false)
        );

        // User validation and role canonicalization.
        assert_eq!(
            model.add_user_with_roles("Иванов", "Иванов И.И.", ["Нет такой"]),
            Err(ModelError::NotFound {
                kind: "role",
                name: "Нет такой".into()
            })
        );
        model
            .add_user_with_roles("Иванов", "Иванов И.И.", ["кладовщик", "Кладовщик"])
            .unwrap();
        assert_eq!(
            model.user("иванов").unwrap().roles,
            vec!["Кладовщик".to_string()]
        );
        assert_eq!(
            model.add_user(UserDef::new("иванов")),
            Err(ModelError::DuplicateName {
                kind: "user",
                name: "иванов".into()
            })
        );
        assert_eq!(
            model.add_user(UserDef::new("  ")),
            Err(ModelError::EmptyName)
        );

        // Assigned role cannot be removed.
        assert_eq!(
            model.remove_role("кладовщик"),
            Err(ModelError::InvalidValue {
                field: "role",
                value: "Кладовщик".into()
            })
        );
        assert!(model.role("Кладовщик").is_some());

        assert!(matches!(
            model.assign_role("Нет", "Кладовщик"),
            Err(ModelError::NotFound { kind: "user", .. })
        ));
        assert!(matches!(
            model.assign_role("Иванов", "Нет"),
            Err(ModelError::NotFound { kind: "role", .. })
        ));
        model.assign_role("иванов", "администратор").unwrap();
        model.assign_role("Иванов", "Администратор").unwrap();
        assert_eq!(
            model.user("Иванов").unwrap().roles,
            vec!["Кладовщик".to_string(), "Администратор".to_string()]
        );
        assert_eq!(model.revoke_role("Иванов", "кладовщик"), Ok(true));
        assert_eq!(model.revoke_role("Иванов", "кладовщик"), Ok(false));
        assert!(model.remove_role("кладовщик").is_ok());
        assert!(model.role("кладовщик").is_none());
        assert!(matches!(
            model.remove_role("кладовщик"),
            Err(ModelError::NotFound { kind: "role", .. })
        ));

        model.set_user_disabled("иванов", true).unwrap();
        assert!(model.user("Иванов").unwrap().disabled);
        model.set_user_disabled("Иванов", false).unwrap();
        assert!(!model.user("Иванов").unwrap().disabled);
        assert!(matches!(
            model.set_user_disabled("Нет", true),
            Err(ModelError::NotFound { kind: "user", .. })
        ));
        assert!(matches!(
            model.remove_user("Нет"),
            Err(ModelError::NotFound { kind: "user", .. })
        ));
        model.remove_user("иванов").unwrap();
        assert!(model.user("Иванов").is_none());
        assert!(model.remove_role("Администратор").is_ok());
    }

    #[test]
    fn from_configuration_imports_roles_and_to_configuration_exports_them() {
        use crate::meta::rights::{RIGHT_GUID_INSERT, RIGHT_GUID_READ, RIGHT_GUID_UPDATE};
        use crate::meta::{
            Configuration, MetadataObject, MetadataRef, ObjectExtras, RoleRights,
        };
        use std::collections::HashMap;

        let mut object_extras = HashMap::new();
        object_extras.insert(
            "Номенклатура".into(),
            ObjectExtras {
                rights: vec![
                    RoleRights {
                        role_guid: "r-store".into(),
                        role_name: "Кладовщик".into(),
                        granted_rights: vec![
                            RIGHT_GUID_READ.into(),
                            RIGHT_GUID_INSERT.into(),
                            RIGHT_GUID_UPDATE.into(),
                        ],
                    },
                    RoleRights {
                        role_guid: "r-admin".into(),
                        role_name: "ПолныеПрава".into(),
                        granted_rights: vec![RIGHT_GUID_READ.into()],
                    },
                ],
                ..Default::default()
            },
        );
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            object_tables: Vec::new(),
            objects: vec![MetadataObject {
                name: "Номенклатура".into(),
                synonym: "Номенклатура".into(),
                kind: ObjectKind::Catalog,
                attributes: Vec::new(),
                tabular_sections: Vec::new(),
                forms: Vec::new(),
                module: String::new(),
                posting: false,
                number_length: 0,
                number_auto: false,
                periodic: false,
            }],
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: vec![MetadataRef {
                guid: "role-empty".into(),
                kind_code: 6,
                name: "ПустаяРоль".into(),
                synonym: "Пустая роль".into(),
            }],
            object_extras,
            common_modules: Vec::new(),
            templates: Vec::new(),
        };

        let model = ConfigModel::from_configuration(&config);
        assert!(model.users.is_empty());
        let names: Vec<&str> = model.roles.iter().map(|r| r.name.as_str()).collect();
        assert!(names.contains(&"Кладовщик"));
        assert!(names.contains(&"ПолныеПрава"));
        assert!(names.contains(&"ПустаяРоль"));
        let storekeeper = model.role("кладовщик").unwrap();
        assert_eq!(
            storekeeper.objects.get("Номенклатура"),
            Some(&vec![Right::Read, Right::Insert, Right::Update])
        );
        assert!(model
            .role("полныеправа")
            .unwrap()
            .global
            .contains(&Right::Administration));
        assert!(model.role("ПустаяРоль").unwrap().objects.is_empty());

        // Add a right without a GUID: it stays in the model only.
        let mut model = model;
        model
            .grant_role_right("Кладовщик", "Номенклатура", Right::Delete)
            .unwrap();
        let exported = model.to_configuration();
        let role_refs: Vec<&MetadataRef> = exported
            .metadata_refs
            .iter()
            .filter(|r| r.kind_code == 6)
            .collect();
        assert_eq!(role_refs.len(), 3);
        for r in &role_refs {
            assert!(!r.guid.is_empty());
            assert_eq!(r.synonym, "");
        }
        let store_ref = role_refs
            .iter()
            .find(|r| r.name == "Кладовщик")
            .expect("storekeeper role ref");
        let extras = exported.object_extras.get("Номенклатура").unwrap();
        let rr = extras
            .rights
            .iter()
            .find(|r| r.role_name == "Кладовщик")
            .expect("storekeeper object rights");
        assert_eq!(rr.role_guid, store_ref.guid);
        assert!(rr.granted_rights.contains(&RIGHT_GUID_READ.to_string()));
        assert!(rr.granted_rights.contains(&RIGHT_GUID_INSERT.to_string()));
        assert!(rr.granted_rights.contains(&RIGHT_GUID_UPDATE.to_string()));
        // Delete has no verified GUID and is not exported.
        assert_eq!(rr.granted_rights.len(), 3);
        assert!(extras.rights.iter().any(|r| r.role_name == "ПолныеПрава"));

        // Roles whose object rights have only unverified GUIDs add no extras.
        let mut plain = ConfigModel::new("Плоская", "Плоская");
        plain.add_catalog("Товары", "Товары").unwrap();
        plain.add_role("Роль").unwrap();
        plain.grant_role_right("Роль", "Товары", Right::Delete).unwrap();
        let exported = plain.to_configuration();
        assert_eq!(exported.metadata_refs.len(), 1);
        assert!(exported.object_extras.is_empty());

        // No roles: metadata_refs and object_extras stay empty as before.
        let mut empty = ConfigModel::new("Пустая", "Пустая");
        empty.add_catalog("Товары", "Товары").unwrap();
        let exported = empty.to_configuration();
        assert!(exported.metadata_refs.is_empty());
        assert!(exported.object_extras.is_empty());
    }

    #[test]
    fn common_modules_round_trip_through_model_text_and_configuration() {
        use crate::meta::CommonModule;
        let mut model = ConfigModel::new("Общие", "Общие");
        model.common_modules.push(CommonModule {
            name: "ОбщегоНазначения".into(),
            synonym: "Общего назначения".into(),
            module: "Функция Тест() Экспорт\n\tВозврат 1;\nКонецФункции".into(),
            server: true,
            server_call: true,
            client: false,
            external_connection: false,
            privileged: true,
            global: false,
            return_values_reuse: 2,
        });
        let config = model.to_configuration();
        assert_eq!(config.common_modules, model.common_modules);
        assert!(config.common_module("общегоназначения").is_some());
        let text = model.save_to_str();
        let parsed = ConfigModel::load_from_str(&text).expect("parse model with common modules");
        assert_eq!(parsed.common_modules, model.common_modules);
        let restored = parsed.to_configuration();
        assert_eq!(restored.common_modules, model.common_modules);
        let imported = ConfigModel::from_configuration(&restored);
        assert_eq!(imported.common_modules, model.common_modules);
    }

    #[test]
    fn passwords_and_row_restrictions_round_trip_project_text() {
        let mut model = ConfigModel::new("Пароли", "Пароли");
        model.add_catalog("Товары", "Товары").unwrap();
        model.add_role("Менеджер").unwrap();
        model
            .set_role_restriction("менеджер", "Товары", "Наименование = 'A'")
            .unwrap();
        // Invalid restrictions are rejected and leave the old value intact.
        assert!(matches!(
            model.set_role_restriction("Менеджер", "Товары", "Наименование ="),
            Err(ModelError::InvalidValue {
                field: "restriction",
                ..
            })
        ));
        assert_eq!(
            model.role("Менеджер").unwrap().row_restrictions("Товары"),
            vec!["Наименование = 'A'".to_string()]
        );
        // Unknown role/object errors.
        assert!(matches!(
            model.set_role_restriction("Нет", "Товары", "А = 1"),
            Err(ModelError::NotFound { kind: "role", .. })
        ));

        model
            .add_user(
                UserDef::new("Иванов")
                    .with_full_name("Иванов И.И.")
                    .with_role("Менеджер")
                    .with_password("секрет"),
            )
            .unwrap();
        model
            .add_user(UserDef::new("Петров").with_role("Менеджер"))
            .unwrap();
        assert!(model.user("Иванов").unwrap().has_password());
        assert!(model.user("Иванов").unwrap().check_password("секрет"));
        assert!(!model.user("Иванов").unwrap().check_password("неверный"));
        assert!(!model.user("Петров").unwrap().has_password());

        // Text format stores only the hash/salt, never the plaintext password.
        let text = model.save_to_str();
        assert!(!text.contains("секрет"), "{}", text);
        assert!(text.contains("password_hash "), "{}", text);
        assert!(text.contains("password_salt "), "{}", text);
        assert!(text.contains("password_iterations "), "{}", text);
        assert!(
            text.contains("  restriction Товары\tНаименование = 'A'\n"),
            "{}",
            text
        );

        let parsed = ConfigModel::load_from_str(&text).expect("parse passwords/restrictions");
        assert_eq!(parsed, model);
        assert_eq!(parsed.save_to_str(), text);
        assert!(parsed.user("иванов").unwrap().check_password("секрет"));
        assert!(!parsed.user("Иванов").unwrap().check_password("неверный"));
        assert!(!parsed.user("Петров").unwrap().has_password());
        assert_eq!(
            parsed.role("Менеджер").unwrap().row_restrictions("товары"),
            vec!["Наименование = 'A'".to_string()]
        );

        // Runtime role/user conversion keeps restrictions and passwords.
        let role = parsed.role("Менеджер").unwrap().to_rights_role();
        assert_eq!(
            role.row_restrictions("Товары"),
            vec!["Наименование = 'A'".to_string()]
        );
        assert_eq!(
            RoleDef::from_rights_role(&role).restrictions,
            parsed.role("Менеджер").unwrap().restrictions
        );
        let user = parsed.user("Иванов").unwrap().to_rights_user();
        assert!(user.has_password());
        assert!(user.check_password("секрет"));
        assert!(!user.check_password("неверный"));

        // Clearing a password removes the fields from the text.
        let mut cleared = parsed.clone();
        cleared.set_user_password("Иванов", "").unwrap();
        assert!(!cleared.user("Иванов").unwrap().has_password());
        let cleared_text = cleared.save_to_str();
        assert!(!cleared_text.contains("password_hash"));
        assert_eq!(ConfigModel::load_from_str(&cleared_text).unwrap(), cleared);

        // Command-style model editing also validates restrictions.
        let mut edited = ConfigModel::new("E", "E");
        edited.add_catalog("Товары", "Товары").unwrap();
        edited.add_role("Роль").unwrap();
        edited
            .set_role_restriction("Роль", "Товары", "Код = '001'")
            .unwrap();
        assert!(edited.clear_role_restriction("Роль", "Товары").unwrap());
        assert!(!edited.clear_role_restriction("Роль", "Товары").unwrap());
    }

    #[test]
    fn legacy_role_user_text_without_passwords_or_restrictions_still_loads() {
        let legacy = "remove1c-config 1\nname Старый\nsynonym Старый\nrole Роль\n  grant Товары Read\nuser Иванов\n  full_name Иванов\n  role Роль\n  disabled false\n";
        let model = ConfigModel::load_from_str(legacy).expect("legacy project loads");
        assert_eq!(model.users.len(), 1);
        assert!(!model.user("Иванов").unwrap().has_password());
        assert!(model.user("Иванов").unwrap().password_hash.is_empty());
        assert!(model.role("Роль").unwrap().restrictions.is_empty());
        assert_eq!(model.save_to_str(), legacy);

        // Malformed password/restriction lines report the line number.
        let err = ConfigModel::load_from_str("remove1c-config 1\nuser У\n  password_hash zz\n")
            .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        let err = ConfigModel::load_from_str("remove1c-config 1\nuser У\n  password_iterations 0\n")
            .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        let err =
            ConfigModel::load_from_str("remove1c-config 1\nrole Р\n  restriction Объект =\n")
                .unwrap_err();
        assert!(err.contains("line 3"), "{}", err);
        assert!(err.contains("invalid row restriction"), "{}", err);
        let err = ConfigModel::load_from_str("remove1c-config 1\nrole Р\n  password_hash ab\n")
            .unwrap_err();
        assert!(err.contains("only allowed inside a user"), "{}", err);
    }

    #[test]
    fn unchanged_register_round_trip_keeps_order_module_and_forms() {
        use crate::meta::{
            Attribute, AttributeRole, FormKind as MetaFormKind, FormMeta, MetadataObject,
            ObjectKind, TypeDef as MetaType,
        };
        let mut config = crate::meta::demo::demo_configuration();
        let attr = |name: &str, role, ty| Attribute {
            name: name.to_string(),
            synonym: name.to_string(),
            ty,
            required: false,
            role,
        };
        let register = MetadataObject {
            name: "Reg".to_string(),
            synonym: "Register".to_string(),
            kind: ObjectKind::AccumulationRegister,
            attributes: vec![
                attr("Dim1", AttributeRole::Dimension, MetaType::String { length: 10 }),
                attr("Res1", AttributeRole::Resource, MetaType::Number { length: 12, precision: 2 }),
                attr("Dim2", AttributeRole::Dimension, MetaType::String { length: 10 }),
                attr("Res2", AttributeRole::Resource, MetaType::Number { length: 12, precision: 2 }),
            ],
            tabular_sections: Vec::new(),
            forms: vec![FormMeta {
                name: "ФормаСписка".to_string(),
                kind: MetaFormKind::List,
                module: "Процедура ПриОткрытии()\nКонецПроцедуры".to_string(),
                layout: None,
            }],
            module: "Функция Тест()\nВозврат 1;\nКонецФункции".to_string(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        config.objects.push(register.clone());
        let info = MetadataObject {
            name: "Info".to_string(),
            synonym: "Info".to_string(),
            kind: ObjectKind::InformationRegister,
            attributes: vec![attr(
                "Res",
                AttributeRole::Resource,
                MetaType::Number { length: 10, precision: 4 },
            )],
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: true,
        };
        config.objects.push(info.clone());

        let model = ConfigModel::from_configuration(&config);
        let back = model.to_configuration();
        let restored_reg = back.object("Reg").unwrap();
        assert_eq!(restored_reg.attributes, register.attributes);
        assert_eq!(restored_reg.module, register.module);
        assert_eq!(restored_reg.forms, register.forms);
        let restored_info = back.object("Info").unwrap();
        assert!(restored_info.periodic);
        assert_eq!(restored_info.attributes, info.attributes);

        // A changed register field still exports the edited definition.
        let mut changed = model.clone();
        changed
            .rename_register_dimension(
                &RegisterRef::accumulation("Reg"),
                "Dim1",
                "Dim1New",
            )
            .unwrap();
        let edited = changed.to_configuration();
        let edited_reg = edited.object("Reg").unwrap();
        assert!(edited_reg.attribute("Dim1New").is_some());
        assert!(edited_reg.attribute("Res1").is_some());
    }
}
