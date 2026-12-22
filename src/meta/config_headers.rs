//! Structural decoders for CONFIG metadata headers.
//!
//! Real 1C CONFIG metadata files are V8 JSON-like records shaped as
//! `{1, header, collection_count, collections...}` where `header` is a
//! positional list (`header[0]` is the metadata class code, `header[1]` is the
//! named descriptor or its container, further slots are class-specific).
//! Historically the loader read those slots with raw `header[index]` lookups.
//! This module centralizes the known header shapes, their minimum lengths and
//! typed accessors so malformed or truncated headers produce descriptive
//! [`HeaderError`] values instead of silently reading wrong slots or panicking.
//!
//! Only decoders that are actually used by the loader live here:
//!
//! * [`CatalogHeader`] — owners (h[12]), based-on (h[32]), hierarchy (h[37]),
//!   input fields (h[42]);
//! * [`DocumentHeader`] - posting (h[19]), autonumbering (h[15]), based-on
//!   (h[22]), registers (h[24]), input fields (h[29]);
//! * [`CommonFormHeader`] - CONFIG class 4 common forms (wrapped tag 12 and
//!   direct descriptor shapes; web services sharing class 4 are rejected);
//! * [`SequenceHeader`] — class 14 (old) and class 6 (new 8.3) sequence
//!   shapes, descriptor and content (h[6] / h[8]);
//! * [`Class2Header`] — CONFIG class 2 template `[2,0,desc]`, data
//!   composition schema template `[2,6,desc]` and functional option
//!   `[2,desc,...]` shapes;
//! * [`RoleRightsFile`] — role rights `.0` resource with typed right GUIDs.

use std::collections::HashMap;
use std::fmt;

use crate::meta::loader::V8Value;
use crate::meta::{InputFieldDef, MetadataRef, ObjectKind};

/// Configuration-wide metadata descriptor index used to resolve GUID header
/// references: `guid -> (class code, name, synonym)`. GUID keys are lowercase.
pub type MetadataIndex = HashMap<String, (i64, String, String)>;

/// Named metadata descriptor decoded from a CONFIG object/file header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedDesc {
    pub guid: String,
    pub name: String,
    pub synonym: String,
}

/// Error returned by structural CONFIG header decoders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderError {
    /// Top-level value is not a CONFIG metadata record `{1, ...}`.
    NotMetadataRecord,
    /// The header (`record[1]`) is missing or is not a list.
    HeaderNotList,
    /// The header has fewer slots than the decoder requires.
    HeaderTooShort { expected: usize, actual: usize },
    /// The header class code differs from the expected one.
    WrongHeaderClass {
        expected: i64,
        actual: Option<i64>,
    },
    /// A required named descriptor could not be decoded from the header.
    MissingDescriptor,
    /// A known header field has an unexpected V8 shape.
    UnexpectedFieldShape { field: &'static str },
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HeaderError::NotMetadataRecord => {
                write!(f, "CONFIG metadata record must be a list starting with 1")
            }
            HeaderError::HeaderNotList => write!(f, "CONFIG metadata header must be a list"),
            HeaderError::HeaderTooShort { expected, actual } => write!(
                f,
                "CONFIG metadata header too short: expected at least {} fields, got {}",
                expected, actual
            ),
            HeaderError::WrongHeaderClass { expected, actual } => write!(
                f,
                "CONFIG metadata header class mismatch: expected {}, got {:?}",
                expected, actual
            ),
            HeaderError::MissingDescriptor => {
                write!(f, "CONFIG metadata header has no named descriptor")
            }
            HeaderError::UnexpectedFieldShape { field } => write!(
                f,
                "CONFIG metadata header field `{}` has unexpected shape",
                field
            ),
        }
    }
}

impl std::error::Error for HeaderError {}

pub(crate) fn value_token(value: &V8Value) -> Option<&str> {
    match value {
        V8Value::Atom(s) | V8Value::Str(s) => Some(s),
        _ => None,
    }
}

pub(crate) fn is_guid_token(s: &str) -> bool {
    s.len() == 36
        && s.as_bytes().iter().enumerate().all(|(i, &b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn parse_synonym(value: &V8Value) -> Option<String> {
    let list = value.as_list()?;
    if list.len() >= 3 {
        let count = list[0].as_f64()?;
        if count > 0.0 {
            return list[2].as_str().map(str::to_string);
        }
    }
    None
}

pub(crate) fn named_desc(value: &V8Value) -> Option<NamedDesc> {
    // Two descriptor shapes occur in real bases:
    //   {3,{1,0,<guid>},"Name",{1,"ru","Synonym"},...}   (demo/older)
    //   {1,{0,0,<guid>},"Name",{1,"ru","Synonym"},"",0,0} (8.3 accounting)
    // Both carry the GUID as the last item of a small id list.
    let list = value.as_list()?;
    if list.len() < 4 {
        return None;
    }
    let id_list = list[1].as_list()?;
    if id_list.len() < 3 {
        return None;
    }
    let guid = value_token(id_list.last()?)?.to_string();
    if !is_guid_token(&guid) {
        return None;
    }
    let name = list[2].as_str()?.to_string();
    if name.is_empty() {
        return None;
    }
    let synonym = parse_synonym(&list[3])
        .or_else(|| list[3].as_str().map(str::to_string))
        .unwrap_or_else(|| name.clone());
    Some(NamedDesc {
        guid,
        name,
        synonym,
    })
}

pub(crate) fn find_named_desc(value: &V8Value) -> Option<NamedDesc> {
    if let Some(desc) = named_desc(value) {
        return Some(desc);
    }
    if let V8Value::List(items) = value {
        for item in items {
            if let Some(desc) = find_named_desc(item) {
                return Some(desc);
            }
        }
    }
    None
}

/// Recursively collect GUID atoms/strings from a decoded V8 value.
pub(crate) fn collect_guid_tokens(value: &V8Value, out: &mut Vec<String>) {
    match value {
        V8Value::Atom(s) | V8Value::Str(s) => {
            if is_guid_token(s) {
                out.push(s.to_ascii_lowercase());
            }
        }
        V8Value::List(items) => {
            for item in items {
                collect_guid_tokens(item, out);
            }
        }
        _ => {}
    }
}

/// Collect every named descriptor in a whole CONFIG record into a GUID map
/// (`guid -> (name, synonym)`), used to resolve attribute references in
/// «Поле ввода» payloads.
pub(crate) fn collect_all_named_descs(
    value: &V8Value,
    out: &mut HashMap<String, (String, String)>,
) {
    if let Some(desc) = named_desc(value) {
        out.entry(desc.guid.to_ascii_lowercase())
            .or_insert((desc.name, desc.synonym));
    }
    if let V8Value::List(items) = value {
        for item in items {
            collect_all_named_descs(item, out);
        }
    }
}

/// Borrowed view of a CONFIG metadata record and its positional header list.
///
/// The full record is kept because some header payloads (for example
/// «Поле ввода») reference attribute descriptors stored in the record's
/// collections.
#[derive(Debug, Clone, Copy)]
pub struct ObjectHeader<'a> {
    value: &'a V8Value,
    header: &'a [V8Value],
}

impl<'a> ObjectHeader<'a> {
    /// Decode the record envelope `{1, header, ...}` and borrow the header.
    pub fn decode(value: &'a V8Value) -> Result<Self, HeaderError> {
        let top = value.as_list().ok_or(HeaderError::NotMetadataRecord)?;
        if top.first().and_then(V8Value::as_f64) != Some(1.0) {
            return Err(HeaderError::NotMetadataRecord);
        }
        let header = top
            .get(1)
            .ok_or(HeaderError::HeaderNotList)?
            .as_list()
            .ok_or(HeaderError::HeaderNotList)?;
        if header.is_empty() {
            return Err(HeaderError::HeaderTooShort {
                expected: 1,
                actual: 0,
            });
        }
        Ok(Self { value, header })
    }

    /// The full CONFIG record this header belongs to.
    pub fn value(&self) -> &'a V8Value {
        self.value
    }

    /// The raw positional header slots (`header[0]` is the class code).
    pub fn fields(&self) -> &'a [V8Value] {
        self.header
    }

    pub fn len(&self) -> usize {
        self.header.len()
    }

    pub fn is_empty(&self) -> bool {
        self.header.is_empty()
    }

    pub fn field(&self, index: usize) -> Option<&'a V8Value> {
        self.header.get(index)
    }

    /// Validate that the header has at least `expected` positional slots.
    pub fn require_len(&self, expected: usize) -> Result<(), HeaderError> {
        if self.header.len() < expected {
            Err(HeaderError::HeaderTooShort {
                expected,
                actual: self.header.len(),
            })
        } else {
            Ok(())
        }
    }

    /// Numeric metadata class code (`header[0]`), when integral.
    pub fn header_code(&self) -> Option<i64> {
        let n = self.header.first()?.as_f64()?;
        if !n.is_finite() || n.fract() != 0.0 || n < i64::MIN as f64 || n > i64::MAX as f64 {
            return None;
        }
        Some(n as i64)
    }

    /// First named descriptor found in `header[1..]` (the main descriptor is
    /// direct in demo/older files and nested in 8.3 accounting files).
    pub fn descriptor(&self) -> Option<NamedDesc> {
        self.header.iter().skip(1).find_map(find_named_desc)
    }

    /// Boolean flag stored as a number (`0`/`1`, or denied rights flags).
    pub fn bool_at(&self, index: usize) -> Option<bool> {
        self.field(index)?.as_f64().map(|n| n != 0.0)
    }

    /// Resolve GUID tokens of header field `index` through the configuration
    /// metadata index, keeping reference order and dropping unresolved and
    /// duplicate entries.
    pub fn refs_at(&self, index: usize, all_meta: &MetadataIndex) -> Vec<MetadataRef> {
        let Some(field) = self.field(index) else {
            return Vec::new();
        };
        let mut tokens = Vec::new();
        collect_guid_tokens(field, &mut tokens);
        let mut out: Vec<MetadataRef> = Vec::new();
        for guid in tokens {
            let Some((code, name, synonym)) = all_meta.get(&guid) else {
                continue;
            };
            if out.iter().any(|r| r.guid == guid) {
                continue;
            }
            out.push(MetadataRef {
                guid,
                kind_code: *code,
                name: name.clone(),
                synonym: synonym.clone(),
            });
        }
        out
    }

    /// Lowercase GUID tokens found in header field `index`, in traversal order.
    pub fn guid_tokens_at(&self, index: usize) -> Vec<String> {
        let Some(field) = self.field(index) else {
            return Vec::new();
        };
        let mut tokens = Vec::new();
        collect_guid_tokens(field, &mut tokens);
        tokens
    }

    /// GUID tokens of header field `index`, sorted and deduplicated (used by
    /// content lists where order is not significant).
    pub fn unique_sorted_guid_tokens_at(&self, index: usize) -> Vec<String> {
        let mut tokens = self.guid_tokens_at(index);
        tokens.sort();
        tokens.dedup();
        tokens
    }

    /// Decode «Поле ввода» fields stored in header field `field_index`.
    /// Catalog field 42 / document field 29. Payload `-3` is the standard
    /// «Наименование», `-2` is «Код» for catalogs and «Номер» for documents;
    /// a GUID list references an attribute descriptor in the same record.
    pub fn input_fields_at(&self, field_index: usize, kind: &ObjectKind) -> Vec<InputFieldDef> {
        let Some(field) = self.field(field_index) else {
            return Vec::new();
        };
        let Some(wrapper) = field.as_list() else {
            return Vec::new();
        };
        let Some(inner) = wrapper.get(1).and_then(|v| v.as_list()) else {
            return Vec::new();
        };
        let count = inner
            .get(1)
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .max(0.0) as usize;
        if count == 0 {
            return Vec::new();
        }
        let mut descs: HashMap<String, (String, String)> = HashMap::new();
        collect_all_named_descs(self.value, &mut descs);
        let mut out: Vec<InputFieldDef> = Vec::new();
        for entry in inner.iter().skip(2).take(count) {
            let Some(parts) = entry.as_list() else {
                continue;
            };
            if parts.len() < 3 {
                continue;
            }
            let payload = &parts[2];
            // Numeric codes are wrapped in a one-element list (`{-3}`), while
            // attribute references are `{0, <guid>}`; accept a bare number too.
            let code = payload
                .as_f64()
                .or_else(|| payload.as_list().filter(|p| p.len() == 1)?.first()?.as_f64());
            let def = if let Some(code) = code {
                let name = match (kind, code as i64) {
                    (_, -3) => "Наименование",
                    (ObjectKind::Catalog, -2) => "Код",
                    (ObjectKind::Document, -2) => "Номер",
                    _ => continue,
                };
                InputFieldDef {
                    name: name.to_string(),
                    synonym: name.to_string(),
                }
            } else {
                let mut tokens = Vec::new();
                collect_guid_tokens(payload, &mut tokens);
                let Some(guid) = tokens.last() else {
                    continue;
                };
                let Some((name, synonym)) = descs.get(guid) else {
                    continue;
                };
                InputFieldDef {
                    name: name.clone(),
                    synonym: synonym.clone(),
                }
            };
            if !out.iter().any(|f| f.name == def.name) {
                out.push(def);
            }
        }
        out
    }
}

/// Typed catalog header (CONFIG class 54/56/57 family) with the header slots
/// observed on real configurations.
#[derive(Debug, Clone, Copy)]
pub struct CatalogHeader<'a> {
    header: ObjectHeader<'a>,
}

impl<'a> CatalogHeader<'a> {
    pub const OWNERS_INDEX: usize = 12;
    pub const BASED_ON_INDEX: usize = 32;
    pub const HIERARCHICAL_INDEX: usize = 37;
    pub const INPUT_FIELDS_INDEX: usize = 42;
    /// Catalog headers are decoded through the «Поле ввода» slot (h[42]).
    pub const MIN_FIELDS: usize = 43;

    /// Decode and validate a catalog metadata record.
    pub fn decode(value: &'a V8Value) -> Result<Self, HeaderError> {
        let header = ObjectHeader::decode(value)?;
        Self::from_object_header(header)
    }

    /// Validate an already decoded header as a catalog header.
    pub fn from_object_header(header: ObjectHeader<'a>) -> Result<Self, HeaderError> {
        header.require_len(Self::MIN_FIELDS)?;
        Ok(Self { header })
    }

    pub fn raw(&self) -> ObjectHeader<'a> {
        self.header
    }

    pub fn header_code(&self) -> Option<i64> {
        self.header.header_code()
    }

    pub fn descriptor(&self) -> Option<NamedDesc> {
        self.header.descriptor()
    }

    /// «Владельцы» (h[12]).
    pub fn owners(&self, all_meta: &MetadataIndex) -> Vec<MetadataRef> {
        self.header.refs_at(Self::OWNERS_INDEX, all_meta)
    }

    /// «Ввод на основании» (h[32]).
    pub fn based_on(&self, all_meta: &MetadataIndex) -> Vec<MetadataRef> {
        self.header.refs_at(Self::BASED_ON_INDEX, all_meta)
    }

    /// «Иерархия» (h[37]).
    pub fn hierarchical(&self) -> Option<bool> {
        self.header.bool_at(Self::HIERARCHICAL_INDEX)
    }

    /// «Поле ввода» (h[42]).
    pub fn input_fields(&self) -> Vec<InputFieldDef> {
        self.header
            .input_fields_at(Self::INPUT_FIELDS_INDEX, &ObjectKind::Catalog)
    }
}

/// Kind of metadata record stored in the CONFIG class 4 family.
///
/// Real configurations mix several metadata kinds under raw class code 4:
/// managed/common forms (`{4,{12|13|14,<desc>,...},...}`), legacy direct
/// common forms (tag-1 descriptor), common templates (MXL/text/binary
/// `{4,{3,<desc>,...},0}`) and common pictures (`{4,{3,<desc>,...},0,0}`,
/// image payload).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommonFormKind {
    Form,
    Template,
    Picture,
}

/// Typed common-form header (CONFIG metadata class 4).
///
/// Observed on `AccBase/1Cv8.1CD` (452 records) in three shapes:
/// * `{1,[4,{12,<desc>,0,1,{2,...}},[0],[0],1],0}` (240 records) - the
///   familiar form descriptor record with tag 12 wraps the named descriptor;
/// * `{1,[4,{1,{0,0,<guid>},"Name",{0},...},0],0}` (193 records) - the named
///   descriptor is stored directly in `header[1]` (legacy tag-1 descriptor);
/// * `{1,[4,<form record>,...],...,<extra collection>}` (19 records) - same
///   descriptor position with an extra top-level collection.
///
/// Real UAT/HRM/UPP `.cf` files additionally store tag-3 descriptors in
/// class 4: `{4,desc,0}` (109/122/327 records) are common templates and
/// `{4,desc,0,0}` (1399/686/173 records) are common pictures. `kind()`
/// distinguishes them; only [`CommonFormKind::Form`] records are common
/// forms.
///
/// Class 13 is *not* a common form in the observed bases: in InfoBaseClone
/// forms use `{1,{0,{13,<desc>}}}` (object form metadata wrapper) and on
/// older bases the direct `{1,{13,<desc>},...}` header is an object-form
/// metadata stream consumed by `form_metadata_desc`. This decoder therefore
/// accepts only class 4.
#[derive(Debug, Clone)]
pub struct CommonFormHeader<'a> {
    header: ObjectHeader<'a>,
    desc: NamedDesc,
    form_tag: Option<i64>,
}

impl<'a> CommonFormHeader<'a> {
    pub const CLASS_CODE: i64 = 4;

    /// Decode and validate a CONFIG class 4 common-form metadata record.
    pub fn decode(value: &'a V8Value) -> Result<Self, HeaderError> {
        let header = ObjectHeader::decode(value)?;
        let actual = header.header_code();
        if actual != Some(Self::CLASS_CODE) {
            return Err(HeaderError::WrongHeaderClass {
                expected: Self::CLASS_CODE,
                actual,
            });
        }
        // Class 4 is shared with web services on real bases
        // (`{1,[4,"http://...",<desc>,...]}`, 19 records on AccBase); a common
        // form always stores a list descriptor at `header[1]`.
        let first = header
            .field(1)
            .filter(|field| field.as_list().is_some())
            .ok_or(HeaderError::UnexpectedFieldShape {
                field: "common form descriptor",
            })?;
        let form_tag = first
            .as_list()
            .and_then(|list| list.first())
            .and_then(V8Value::as_f64)
            .map(|n| n as i64)
            .filter(|n| matches!(*n, 12 | 13 | 14));
        let desc = named_desc(first)
            .or_else(|| find_named_desc(first))
            .or_else(|| header.descriptor())
            .ok_or(HeaderError::MissingDescriptor)?;
        Ok(Self {
            header,
            desc,
            form_tag,
        })
    }

    pub fn raw(&self) -> ObjectHeader<'a> {
        self.header
    }

    pub fn descriptor(&self) -> &NamedDesc {
        &self.desc
    }

    pub fn guid(&self) -> &str {
        &self.desc.guid
    }

    pub fn name(&self) -> &str {
        &self.desc.name
    }

    pub fn synonym(&self) -> &str {
        &self.desc.synonym
    }

    /// Wrapping form-record tag (`12`, `13`, `14`) when `header[1]` is a form
    /// descriptor record; `None` when the descriptor is stored directly.
    pub fn form_tag(&self) -> Option<i64> {
        self.form_tag
    }

    /// Metadata kind encoded by this class-4 record's header shape.
    ///
    /// Real UAT/HRM/UPP configurations store common templates as a direct
    /// descriptor with header length 3 (`{4,desc,0}`), common pictures with
    /// header length 4 (`{4,desc,0,0}`) and common forms with a form record
    /// wrapper (`form_tag()` = 12/13/14). Older direct descriptor shapes that
    /// are not covered by the known template/picture layouts remain forms.
    pub fn kind(&self) -> CommonFormKind {
        if self.form_tag.is_some() {
            return CommonFormKind::Form;
        }
        match self.header.len() {
            3 => CommonFormKind::Template,
            4 => CommonFormKind::Picture,
            _ => CommonFormKind::Form,
        }
    }
}

/// Typed document header (CONFIG class 38/40 family) with the header slots
/// observed on real configurations.
#[derive(Debug, Clone, Copy)]
pub struct DocumentHeader<'a> {
    header: ObjectHeader<'a>,
}

impl<'a> DocumentHeader<'a> {
    /// Numbering properties, observed on InfoBaseClone/AccBase and verified
    /// against 1C configurator XML dumps (`DumpConfigToFiles`) by mutating each
    /// header slot on a temporary base copy:
    /// * `h[11]` NumberType (`0` Number, `1` String);
    /// * `h[12]` NumberLength;
    /// * `h[13]` NumberPeriodicity (`0` Nonperiodical, `1` Year, ...);
    /// * `h[14]` CheckUnique (`0` false, `1` true);
    /// * `h[15]` Autonumbering (`0` false, `1` true);
    /// * `h[44]` NumberAllowedLength (`0` Fixed, `1` Variable).
    pub const NUMBER_TYPE_INDEX: usize = 11;
    pub const NUMBER_LENGTH_INDEX: usize = 12;
    pub const NUMBER_PERIODICITY_INDEX: usize = 13;
    pub const CHECK_UNIQUE_INDEX: usize = 14;
    pub const NUMBER_AUTO_INDEX: usize = 15;
    /// Posting properties: `h[19]` Posting (`0` Allow, `1` Deny),
    /// `h[20]` RegisterRecordsDeletion (`0` AutoDelete, `2` AutoDeleteOnUnpost),
    /// `h[21]` RealTimePosting (`0` Allow, `1` Deny).
    pub const POSTING_INDEX: usize = 19;
    pub const REGISTER_RECORDS_DELETION_INDEX: usize = 20;
    pub const REAL_TIME_POSTING_INDEX: usize = 21;
    pub const BASED_ON_INDEX: usize = 22;
    pub const USE_STANDARD_COMMANDS_INDEX: usize = 23;
    pub const REGISTERS_INDEX: usize = 24;
    pub const INCLUDE_HELP_IN_CONTENTS_INDEX: usize = 25;
    pub const SEQUENCE_FILLING_INDEX: usize = 28;
    pub const INPUT_FIELDS_INDEX: usize = 29;
    pub const DATA_LOCK_CONTROL_MODE_INDEX: usize = 30;
    pub const FULL_TEXT_SEARCH_INDEX: usize = 31;
    pub const POST_IN_PRIVILEGED_MODE_INDEX: usize = 33;
    pub const UNPOST_IN_PRIVILEGED_MODE_INDEX: usize = 34;
    pub const REGISTER_RECORDS_WRITING_INDEX: usize = 43;
    pub const NUMBER_ALLOWED_LENGTH_INDEX: usize = 44;
    pub const CHOICE_HISTORY_ON_INPUT_INDEX: usize = 49;
    pub const DATA_HISTORY_INDEX: usize = 50;
    /// Document headers are decoded through the «Поле ввода» slot (h[29]).
    pub const MIN_FIELDS: usize = 30;

    /// Decode and validate a document metadata record.
    pub fn decode(value: &'a V8Value) -> Result<Self, HeaderError> {
        let header = ObjectHeader::decode(value)?;
        Self::from_object_header(header)
    }

    /// Validate an already decoded header as a document header.
    pub fn from_object_header(header: ObjectHeader<'a>) -> Result<Self, HeaderError> {
        header.require_len(Self::MIN_FIELDS)?;
        Ok(Self { header })
    }

    pub fn raw(&self) -> ObjectHeader<'a> {
        self.header
    }

    pub fn header_code(&self) -> Option<i64> {
        self.header.header_code()
    }

    pub fn descriptor(&self) -> Option<NamedDesc> {
        self.header.descriptor()
    }

    /// «Ввод на основании» (h[22]).
    pub fn based_on(&self, all_meta: &MetadataIndex) -> Vec<MetadataRef> {
        self.header.refs_at(Self::BASED_ON_INDEX, all_meta)
    }

    /// «Движения»: registers the document can write to (h[24]).
    pub fn registers(&self, all_meta: &MetadataIndex) -> Vec<MetadataRef> {
        self.header.refs_at(Self::REGISTERS_INDEX, all_meta)
    }

    /// «Поле ввода» (h[29]).
    pub fn input_fields(&self) -> Vec<InputFieldDef> {
        self.header
            .input_fields_at(Self::INPUT_FIELDS_INDEX, &ObjectKind::Document)
    }

    /// Posting allowed (`Проведение`: h[19], `0` Allow / `1` Deny).
    /// Verified on a temporary InfoBaseClone copy via 1C configurator XML
    /// dump: flipping h[19] `0 -> 1` changes `<Posting>Allow</Posting>` to
    /// `<Posting>Deny</Posting>`. AccBase: 234 Allow / 34 Deny.
    pub fn posting(&self) -> Option<bool> {
        self.header.bool_at(Self::POSTING_INDEX).map(|deny| !deny)
    }

    /// Autonumbering (`Автонумерация`: h[15], `0` false / `1` true).
    /// Verified on a temporary InfoBaseClone copy: flipping h[15] `1 -> 0`
    /// changes `<Autonumbering>true</Autonumbering>` to `false`.
    pub fn number_auto(&self) -> Option<bool> {
        self.header.bool_at(Self::NUMBER_AUTO_INDEX)
    }

    /// Check number uniqueness (`Контроль уникальности`: h[14]).
    pub fn check_unique(&self) -> Option<bool> {
        self.header.bool_at(Self::CHECK_UNIQUE_INDEX)
    }

    /// Number length (h[12], also mirrored in DBSCHEMA's `Number` field).
    pub fn number_length(&self) -> Option<u32> {
        let n = self.header.field(Self::NUMBER_LENGTH_INDEX)?.as_f64()?;
        if !n.is_finite() || n < 0.0 || n > u32::MAX as f64 {
            return None;
        }
        Some(n as u32)
    }

    /// Number type (h[11]): `true` for String (`1`), `false` for Number (`0`).
    pub fn number_type_is_string(&self) -> Option<bool> {
        self.header.bool_at(Self::NUMBER_TYPE_INDEX)
    }
}

/// Typed sequence header: CONFIG class 14 (old shape)
/// `[14, guid x4, {2, desc, type}, content, ...]` and class 6 (new 8.3 shape)
/// `[6, guid x6, {0, desc}, {0, content}, {0, register}, ...]`.
#[derive(Debug, Clone)]
pub struct SequenceHeader<'a> {
    header: ObjectHeader<'a>,
    desc: NamedDesc,
    content_index: usize,
    class_code: i64,
}

impl<'a> SequenceHeader<'a> {
    pub const CLASS_CODE: i64 = 14;
    /// New format (UATPro 2.2 / BP 3.0 metadata files) sequence class code.
    pub const NEW_CLASS_CODE: i64 = 6;
    /// Old numbering (UPP 1.3) sequence class code: `[5, guid x6, {0,desc},
    /// {0,N,content}, {0,0}, 1, 0]` (top-level record has 4 slots).
    pub const OLD_CLASS_CODE: i64 = 5;
    pub const OLD_DESC_INDEX: usize = 7;
    pub const OLD_CONTENT_INDEX: usize = 8;
    pub const OLD_MIN_FIELDS: usize = 9;
    /// Field h[5] is the sequence type descriptor `{2, desc, {Pattern,...}}`;
    /// a plain class 14 constant has a different shape here.
    pub const TYPE_INDEX: usize = 5;
    /// Field h[6] lists the documents whose records belong to the sequence.
    pub const CONTENT_INDEX: usize = 6;
    pub const MIN_FIELDS: usize = 7;
    /// New shape descriptor container index and content index.
    pub const NEW_DESC_INDEX: usize = 7;
    pub const NEW_CONTENT_INDEX: usize = 8;
    pub const NEW_MIN_FIELDS: usize = 9;

    /// Recognize and decode a sequence metadata record.
    pub fn decode(value: &'a V8Value) -> Result<Self, HeaderError> {
        let header = ObjectHeader::decode(value)?;
        let actual = header.header_code();
        if actual == Some(Self::NEW_CLASS_CODE) {
            return Self::decode_new(header);
        }
        if actual == Some(Self::OLD_CLASS_CODE) {
            return Self::decode_old(header);
        }
        if actual != Some(Self::CLASS_CODE) {
            return Err(HeaderError::WrongHeaderClass {
                expected: Self::CLASS_CODE,
                actual,
            });
        }
        header.require_len(Self::MIN_FIELDS)?;
        let type_field = header
            .field(Self::TYPE_INDEX)
            .and_then(V8Value::as_list)
            .ok_or(HeaderError::UnexpectedFieldShape {
                field: "sequence type",
            })?;
        // The new-format FilterCriterion also uses class 14:
        // `{1,[14, guid x4, {2, desc, {Pattern, {"#", ...}...}}, content...], ...}`
        // with extra top-level collections and reference-typed pattern list.
        // A legacy sequence has a boolean `{Pattern,{B}}` type and two
        // top-level slots `{1, header, 0}`.
        let top_len = header.value().as_list().map(|t| t.len()).unwrap_or(0);
        let pattern_is_ref = type_field
            .get(2)
            .and_then(V8Value::as_list)
            .and_then(|pattern| pattern.get(1))
            .and_then(V8Value::as_list)
            .and_then(|ty| ty.first())
            .and_then(value_token)
            == Some("#");
        if top_len >= 5 || pattern_is_ref {
            return Err(HeaderError::UnexpectedFieldShape {
                field: "sequence type",
            });
        }
        let desc = header
            .descriptor()
            .or_else(|| find_named_desc(header.value()))
            .ok_or(HeaderError::MissingDescriptor)?;
        Ok(Self {
            header,
            desc,
            content_index: Self::CONTENT_INDEX,
            class_code: Self::CLASS_CODE,
        })
    }

    fn decode_new(header: ObjectHeader<'a>) -> Result<Self, HeaderError> {
        header.require_len(Self::NEW_MIN_FIELDS)?;
        let desc = header
            .field(Self::NEW_DESC_INDEX)
            .and_then(find_named_desc)
            .or_else(|| header.descriptor())
            .or_else(|| find_named_desc(header.value()))
            .ok_or(HeaderError::MissingDescriptor)?;
        if header
            .field(Self::NEW_CONTENT_INDEX)
            .and_then(V8Value::as_list)
            .is_none()
        {
            return Err(HeaderError::UnexpectedFieldShape {
                field: "sequence content",
            });
        }
        Ok(Self {
            header,
            desc,
            content_index: Self::NEW_CONTENT_INDEX,
            class_code: Self::NEW_CLASS_CODE,
        })
    }

    fn decode_old(header: ObjectHeader<'a>) -> Result<Self, HeaderError> {
        // Class 5 is also used by old-numbering constants with a nested
        // value/pattern header (top-level record has 3 slots); a sequence has
        // four top-level slots and a descriptor/content list pair at h[7]/h[8].
        let top_len = header.value().as_list().map(|t| t.len()).unwrap_or(0);
        if top_len < 4 {
            return Err(HeaderError::UnexpectedFieldShape {
                field: "old sequence header",
            });
        }
        header.require_len(Self::OLD_MIN_FIELDS)?;
        let desc = header
            .field(Self::OLD_DESC_INDEX)
            .and_then(find_named_desc)
            .or_else(|| header.descriptor())
            .or_else(|| find_named_desc(header.value()))
            .ok_or(HeaderError::MissingDescriptor)?;
        let Some(content) = header
            .field(Self::OLD_CONTENT_INDEX)
            .and_then(V8Value::as_list)
        else {
            return Err(HeaderError::UnexpectedFieldShape {
                field: "sequence content",
            });
        };
        if content.first().and_then(V8Value::as_f64) != Some(0.0) {
            return Err(HeaderError::UnexpectedFieldShape {
                field: "sequence content",
            });
        }
        Ok(Self {
            header,
            desc,
            content_index: Self::OLD_CONTENT_INDEX,
            class_code: Self::OLD_CLASS_CODE,
        })
    }

    pub fn raw(&self) -> ObjectHeader<'a> {
        self.header
    }

    /// Raw CONFIG class code this sequence was stored with (14 or 6).
    pub fn kind_code(&self) -> i64 {
        self.class_code
    }

    pub fn descriptor(&self) -> &NamedDesc {
        &self.desc
    }

    pub fn guid(&self) -> &str {
        &self.desc.guid
    }

    pub fn name(&self) -> &str {
        &self.desc.name
    }

    pub fn synonym(&self) -> &str {
        &self.desc.synonym
    }

    /// Lowercase GUID tokens of the content field, sorted and deduplicated.
    pub fn content_guids(&self) -> Vec<String> {
        self.header
            .unique_sorted_guid_tokens_at(self.content_index)
    }
}

/// CONFIG class 2 comes in several distinct real shapes sharing the same raw
/// class code:
/// * template `[2, <kind>, desc]` where kind 0 is a spreadsheet (MXL), kind 6 a
///   data composition schema and other numeric kinds (1 text/binary, 3, 4, 7,
///   9, ...) are other template containers;
/// * functional option `[2, desc, parent_guid, {content}, 1]` (header length 5);
/// * common command `[2, desc, "", comment, ..., handler, ...]` (header length
///   10) or the compact form-record variant (`header length 2`);
/// * HTTP service `[2, "name", desc, ...]` (header length 5, string h[1]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Class2Header {
    Template(NamedDesc),
    DcsTemplate(NamedDesc),
    /// Template with a numeric kind other than 0 (MXL) or 6 (DCS).
    OtherTemplate(NamedDesc, i64),
    FunctionalOption(NamedDesc),
    /// Common command (class 2 command record), not a functional option.
    CommonCommand(NamedDesc),
}

impl Class2Header {
    pub const CLASS_CODE: i64 = 2;

    /// Decode a class 2 record. Returns `None` when the value is not a class 2
    /// metadata record or matches neither known class 2 shape (for example an
    /// HTTP service record with a string at `header[1]`, or a payload that
    /// happens to carry header code 2).
    pub fn decode(value: &V8Value) -> Option<Self> {
        let top = value.as_list()?;
        if top.first()?.as_f64() != Some(1.0) {
            return None;
        }
        let header = top.get(1)?.as_list()?;
        if header.first()?.as_f64() != Some(2.0) {
            return None;
        }
        let h1 = header.get(1)?;
        if let Some(kind) = h1.as_f64() {
            let kind = kind as i64;
            let desc = named_desc(header.get(2)?)?;
            return Some(match kind {
                0 => Class2Header::Template(desc),
                6 => Class2Header::DcsTemplate(desc),
                other if other >= 0 => Class2Header::OtherTemplate(desc, other),
                _ => return None,
            });
        }
        let desc_list = h1.as_list()?;
        if desc_list.is_empty() {
            return None;
        }
        // Common command variants: long command header (10 slots) and the
        // nested compact command record (2 slots whose h[1] is `[0|1, ids,
        // record]` with the descriptor inside the nested record).
        if header.len() == 10 {
            if let Some(desc) = named_desc(h1) {
                return Some(Class2Header::CommonCommand(desc));
            }
        }
        if header.len() == 2 {
            let nested_tag = desc_list.first().and_then(V8Value::as_f64);
            if matches!(nested_tag, Some(0.0) | Some(1.0)) {
                if let Some(desc) = find_named_desc(h1) {
                    return Some(Class2Header::CommonCommand(desc));
                }
            }
        }
        // Functional option: `[2, desc, parent, {content}, 1]`.
        if header.len() <= 6 {
            if let Some(desc) = named_desc(h1) {
                return Some(Class2Header::FunctionalOption(desc));
            }
        }
        None
    }

    pub fn desc(&self) -> &NamedDesc {
        match self {
            Class2Header::Template(desc)
            | Class2Header::DcsTemplate(desc)
            | Class2Header::OtherTemplate(desc, _)
            | Class2Header::FunctionalOption(desc)
            | Class2Header::CommonCommand(desc) => desc,
        }
    }

    /// Template kind code (`0` MXL, `6` DCS, or the raw numeric kind).
    pub fn template_kind(&self) -> Option<i64> {
        match self {
            Class2Header::Template(_) => Some(0),
            Class2Header::DcsTemplate(_) => Some(6),
            Class2Header::OtherTemplate(_, kind) => Some(*kind),
            _ => None,
        }
    }

    /// Any CONFIG class 2 template, including data composition schemas and
    /// non-MXL template kinds.
    pub fn is_template(&self) -> bool {
        matches!(
            self,
            Class2Header::Template(_)
                | Class2Header::DcsTemplate(_)
                | Class2Header::OtherTemplate(_, _)
        )
    }

    /// Spreadsheet/print template (`header[1] == 0`).
    pub fn is_mxl_template(&self) -> bool {
        matches!(self, Class2Header::Template(_))
    }

    /// Data composition schema template (`header[1] == 6`).
    pub fn is_dcs_template(&self) -> bool {
        matches!(self, Class2Header::DcsTemplate(_))
    }

    pub fn is_functional_option(&self) -> bool {
        matches!(self, Class2Header::FunctionalOption(_))
    }

    pub fn is_common_command(&self) -> bool {
        matches!(self, Class2Header::CommonCommand(_))
    }
}

/// Typed lower-case right GUID from a role rights file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RightGuid(pub String);

impl RightGuid {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for RightGuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for RightGuid {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for RightGuid {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

/// One object entry in a role rights file: the object GUID and the right GUIDs
/// explicitly granted (value `1`) to the role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleRightsEntry {
    pub object_guid: String,
    pub granted_rights: Vec<RightGuid>,
}

/// One row-level restriction (RLS) expression decoded from a role rights file,
/// attached to an object and (in the source data) to one right GUID.
///
/// The expression text is preserved as stored in CONFIG: it may be a plain
/// predicate (`ГДЕ Автор = &ТекущийПользователь`) or a 1C access-restriction
/// template script (`#Если ... #Тогда #ДляОбъекта("") ... #КонецЕсли`).
/// Template scripts are not expanded by the parser (they reference session
/// parameters and configuration metadata); [`rls_template_refs`] extracts the
/// template names they call.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RoleRightsRestriction {
    /// Object (metadata descriptor) GUID, lower-case.
    pub object_guid: String,
    /// Right GUID the restriction was stored on, lower-case.
    pub right_guid: String,
    /// Raw restriction expression text, trimmed.
    pub expression: String,
}

/// Access-restriction template declared in a role rights file (the `top[2]`
/// collection): `[signature, body]`, for example
/// `"ДляОбъекта(ПолеОбъекта)"` with the template source as its body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleRlsTemplate {
    /// Full signature as stored, including the parameter list.
    pub signature: String,
    /// Template name without the parameter list (`ДляОбъекта`).
    pub name: String,
    /// Parameter names from the signature (`ПолеОбъекта`).
    pub params: Vec<String>,
    /// Template source text (preprocessor/query script).
    pub body: String,
}

/// Extract `#TemplateName(...)` calls from an RLS expression. Preprocessor
/// directives without an argument list (`#Если`, `#Тогда`, `#КонецЕсли`, ...)
/// are not template calls and are skipped. Result keeps first-seen order and
/// is deduplicated.
pub fn rls_template_refs(expression: &str) -> Vec<String> {
    let chars: Vec<char> = expression.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] != '#' {
            i += 1;
            continue;
        }
        i += 1;
        let start = i;
        while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
            i += 1;
        }
        if i == start {
            continue;
        }
        let name: String = chars[start..i].iter().collect();
        let mut j = i;
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        if chars.get(j) == Some(&'(') && !out.iter().any(|existing| existing == &name) {
            out.push(name);
        }
    }
    out
}

fn split_template_signature(signature: &str) -> (String, Vec<String>) {
    let trimmed = signature.trim();
    if let Some(open) = trimmed.find('(') {
        let name = trimmed[..open].trim().to_string();
        let rest = trimmed[open + 1..]
            .trim_end()
            .trim_end_matches(')')
            .trim();
        let params = if rest.is_empty() {
            Vec::new()
        } else {
            rest.split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect()
        };
        (name, params)
    } else {
        (trimmed.to_string(), Vec::new())
    }
}

fn parse_rls_record(record: &V8Value) -> Option<String> {
    let list = record.as_list()?;
    // Observed record shape: `[1, "<expression>", 0]` with an optional
    // trailing parameter list for parameterised template calls. Take the
    // string before any nested parameter list (or at index 1).
    if let Some(text) = list
        .iter()
        .take_while(|v| !matches!(v, V8Value::List(_)))
        .skip(1)
        .find_map(V8Value::as_str)
    {
        return Some(text.to_string());
    }
    list.get(1).and_then(V8Value::as_str).map(str::to_string)
}

fn parse_rls_item(item: &V8Value, object_guid: &str, out: &mut Vec<RoleRightsRestriction>) {
    let Some(list) = item.as_list() else {
        return;
    };
    if list.len() < 2 {
        return;
    }
    let Some(right_guid) = value_token(&list[0]) else {
        return;
    };
    if !is_guid_token(right_guid) {
        return;
    }
    let Some(inner) = list[1].as_list() else {
        return;
    };
    // `[count, record...]`; tolerate a missing count by scanning every list.
    let records: &[V8Value] = if inner.first().map(|v| v.as_f64().is_some()).unwrap_or(false) {
        &inner[1..]
    } else {
        inner
    };
    let right_guid = right_guid.to_ascii_lowercase();
    for record in records {
        let Some(expression) = parse_rls_record(record) else {
            continue;
        };
        let expression = expression.trim();
        if expression.is_empty() {
            continue;
        }
        let restriction = RoleRightsRestriction {
            object_guid: object_guid.to_string(),
            right_guid: right_guid.clone(),
            expression: expression.to_string(),
        };
        if !out.iter().any(|existing| existing == &restriction) {
            out.push(restriction);
        }
    }
}

fn parse_rls_tail(rights_block: &[V8Value], object_guid: &str, out: &mut Vec<RoleRightsRestriction>) {
    if rights_block.is_empty() {
        return;
    }
    let flag = rights_block[0].as_f64().unwrap_or(0.0) as i64;
    // Format observed on real configurations:
    //   flag 0: `[0, right_guid, value, ...]` (no RLS)
    //   flag 1: `[1, right_count, right_guid, value, ..., rls_count,
    //            [right_guid, [expr_count, [1, "expr", ...], ...]], ...]`
    // Locate where the right pairs end and the RLS tail begins.
    let mut tail_start = None;
    if flag == 1 {
        if let Some(count) = rights_block.get(1).and_then(V8Value::as_f64) {
            if count.is_finite() && count >= 0.0 {
                let count = count as usize;
                if let Some(start) = 2usize.checked_add(count.saturating_mul(2)) {
                    if start <= rights_block.len() {
                        tail_start = Some(start);
                    }
                }
            }
        }
    }
    let tail_start = match tail_start {
        Some(start) => start,
        None => {
            let mut j = 1usize;
            while j + 1 < rights_block.len()
                && value_token(&rights_block[j])
                    .map(is_guid_token)
                    .unwrap_or(false)
                && rights_block[j + 1].as_f64().is_some()
            {
                j += 2;
            }
            j
        }
    };
    if tail_start >= rights_block.len() {
        return;
    }
    let tail = &rights_block[tail_start..];
    // The tail begins with the RLS item count; tolerate a missing/wrong count
    // by scanning every remaining list-shaped item that looks like an RLS
    // item (`[guid, [records...]]`).
    let has_count = tail.first().and_then(V8Value::as_f64).is_some();
    let items: &[V8Value] = if has_count { &tail[1..] } else { tail };
    for item in items {
        parse_rls_item(item, object_guid, out);
    }
}

/// Decoded CONFIG `<role_guid>.0` role rights file:
/// `[version, [count, [[1, object_guid, 0, 0], [0, group_guid, 1,
/// right_guid, value, ...]], ...], [template_count, [signature, body], ...],
/// ...]`. Each object's rights block may end with a row-level security (RLS)
/// tail `[rls_count, [right_guid, [expr_count, [1, expression, ...], ...]],
/// ...]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoleRightsFile {
    pub entries: Vec<RoleRightsEntry>,
    /// Row-level restriction expressions decoded from the rights blocks.
    pub restrictions: Vec<RoleRightsRestriction>,
    /// Access-restriction templates declared at `top[2]`.
    pub templates: Vec<RoleRlsTemplate>,
}

impl RoleRightsFile {
    /// Tolerant parser: malformed/truncated entries are skipped, never panic.
    pub fn parse(value: &V8Value) -> Self {
        let Some(top) = value.as_list() else {
            return Self::default();
        };
        if top.len() < 2 {
            return Self::default();
        }
        let Some(block) = top[1].as_list() else {
            return Self::default();
        };
        let count = block
            .first()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .max(0.0) as usize;
        let mut entries = Vec::new();
        let mut restrictions = Vec::new();
        for item in block.iter().skip(1).take(count) {
            let Some(pair) = item.as_list() else {
                continue;
            };
            if pair.len() < 2 {
                continue;
            }
            let Some(obj_hdr) = pair[0].as_list() else {
                continue;
            };
            let Some(obj_guid) = obj_hdr.get(1).and_then(value_token) else {
                continue;
            };
            if !is_guid_token(obj_guid) {
                continue;
            }
            let object_guid = obj_guid.to_ascii_lowercase();
            let Some(rights_block) = pair[1].as_list() else {
                continue;
            };
            parse_rls_tail(rights_block, &object_guid, &mut restrictions);
            let mut granted: Vec<RightGuid> = Vec::new();
            let mut i = 3usize;
            while i + 1 < rights_block.len() {
                let Some(right_guid) = value_token(&rights_block[i]) else {
                    i += 1;
                    continue;
                };
                if !is_guid_token(right_guid) {
                    i += 1;
                    continue;
                }
                if rights_block[i + 1].as_f64() == Some(1.0) {
                    let guid = right_guid.to_ascii_lowercase();
                    if !granted.iter().any(|g| g.as_str() == guid) {
                        granted.push(RightGuid::new(guid));
                    }
                }
                i += 2;
            }
            if !granted.is_empty() {
                entries.push(RoleRightsEntry {
                    object_guid,
                    granted_rights: granted,
                });
            }
        }
        let mut templates = Vec::new();
        if let Some(template_block) = top.get(2).and_then(V8Value::as_list) {
            let template_count = template_block
                .first()
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
                .max(0.0) as usize;
            for item in template_block.iter().skip(1).take(template_count) {
                let Some(pair) = item.as_list() else {
                    continue;
                };
                if pair.len() < 2 {
                    continue;
                }
                let Some(signature) = value_token(&pair[0]) else {
                    continue;
                };
                let Some(body) = value_token(&pair[1]) else {
                    continue;
                };
                let signature = signature.trim();
                if signature.is_empty() {
                    continue;
                }
                let (name, params) = split_template_signature(signature);
                if name.is_empty() {
                    continue;
                }
                templates.push(RoleRlsTemplate {
                    signature: signature.to_string(),
                    name,
                    params,
                    body: body.to_string(),
                });
            }
        }
        Self {
            entries,
            restrictions,
            templates,
        }
    }

    pub fn entries(&self) -> &[RoleRightsEntry] {
        &self.entries
    }

    /// Row-level restriction expressions decoded from the file, in file order.
    pub fn restrictions(&self) -> &[RoleRightsRestriction] {
        &self.restrictions
    }

    /// Restrictions attached to one object GUID (case-insensitive).
    pub fn restrictions_for_object(&self, object_guid: &str) -> Vec<&RoleRightsRestriction> {
        let wanted = object_guid.trim().to_ascii_lowercase();
        self.restrictions
            .iter()
            .filter(|r| r.object_guid == wanted)
            .collect()
    }

    /// Access-restriction templates declared in the file.
    pub fn templates(&self) -> &[RoleRlsTemplate] {
        &self.templates
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.restrictions.is_empty() && self.templates.is_empty()
    }
}

/// Parse a role rights `.0` payload into a typed [`RoleRightsFile`].
pub fn parse_role_rights(value: &V8Value) -> RoleRightsFile {
    RoleRightsFile::parse(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::loader::parse_v8_json;

    fn parse(text: &str) -> V8Value {
        parse_v8_json(text).unwrap()
    }

    /// Accounting 8.3 descriptor shape with a nested id list.
    fn desc_v8(guid: &str, name: &str, syn: &str) -> String {
        format!(
            r#"{{2,{{1,0,{guid}}},"{name}",{{1,"ru","{syn}"}},"",0,0,00000000-0000-0000-0000-000000000000}}"#
        )
    }

    /// Demo/older descriptor shape with tag 3 and id list `{1,0,guid}`.
    fn old_desc_v8(guid: &str, name: &str, syn: &str) -> String {
        format!(r#"{{3,{{1,0,{guid}}},"{name}",{{1,"ru","{syn}"}},""}}"#)
    }

    fn ref_payload_guid(guid: &str) -> String {
        format!(r##"{{"#",157fa490-4ce9-11d4-9415-008048da11f9,{{1,{guid}}}}}"##)
    }

    fn ref_list(guids: &[&str]) -> String {
        let refs = guids
            .iter()
            .map(|g| ref_payload_guid(g))
            .collect::<Vec<_>>()
            .join(",");
        format!(r#"{{0,{},{}}}"#, guids.len(), refs)
    }

    fn input_field(code: i64) -> String {
        format!(
            r##"{{"#",60ea359f-3a6e-48bb-8e71-d2a457572918,{{{code}}}}}"##
        )
    }

    fn input_field_ref(guid: &str) -> String {
        format!(
            r##"{{"#",60ea359f-3a6e-48bb-8e71-d2a457572918,{{0,{guid}}}}}"##
        )
    }

    fn input_fields_wrapper(items: &[String]) -> String {
        format!(
            r#"{{1,{{0,{},{}}}}}"#,
            items.len(),
            items.join(",")
        )
    }

    #[test]
    fn decodes_catalog_header_golden_fixture() {
        let cat_guid = "10000000-0000-0000-0000-000000000001";
        let owner_guid = "10000000-0000-0000-0000-000000000002";
        let base_guid = "10000000-0000-0000-0000-000000000003";
        let attr_guid = "10000000-0000-0000-0000-000000000008";
        let attr_desc = desc_v8(attr_guid, "Артикул", "Артикул товара");

        let mut header = vec!["0".to_string(); CatalogHeader::MIN_FIELDS];
        header[0] = "56".into();
        header[1] = desc_v8(cat_guid, "СправочникТест", "Справочник тест");
        // Duplicate owner + unresolved GUID must be dropped/kept in order.
        header[CatalogHeader::OWNERS_INDEX] = ref_list(&[owner_guid, owner_guid]);
        header[CatalogHeader::BASED_ON_INDEX] = ref_list(&[base_guid]);
        header[CatalogHeader::HIERARCHICAL_INDEX] = "1".into();
        header[CatalogHeader::INPUT_FIELDS_INDEX] = input_fields_wrapper(&[
            input_field(-3),
            input_field(-2),
            input_field_ref(attr_guid),
        ]);
        let value = parse(&format!(
            r#"{{1,{{{}}},0,{attr_desc}}}"#,
            header.join(",")
        ));

        let decoded = CatalogHeader::decode(&value).expect("catalog header");
        assert_eq!(decoded.header_code(), Some(56));
        assert_eq!(decoded.raw().len(), 43);
        assert_eq!(
            decoded.descriptor().unwrap(),
            NamedDesc {
                guid: cat_guid.into(),
                name: "СправочникТест".into(),
                synonym: "Справочник тест".into(),
            }
        );

        let meta: MetadataIndex = HashMap::from([
            (
                owner_guid.to_string(),
                (56, "ВладелецТест".to_string(), "Владелец тест".to_string()),
            ),
            (
                base_guid.to_string(),
                (56, "ОснованиеТест".to_string(), "Основание тест".to_string()),
            ),
        ]);
        assert_eq!(
            decoded.owners(&meta),
            vec![MetadataRef {
                guid: owner_guid.into(),
                kind_code: 56,
                name: "ВладелецТест".into(),
                synonym: "Владелец тест".into(),
            }]
        );
        assert_eq!(
            decoded.based_on(&meta),
            vec![MetadataRef {
                guid: base_guid.into(),
                kind_code: 56,
                name: "ОснованиеТест".into(),
                synonym: "Основание тест".into(),
            }]
        );
        assert_eq!(decoded.hierarchical(), Some(true));
        assert_eq!(
            decoded.input_fields(),
            vec![
                InputFieldDef {
                    name: "Наименование".into(),
                    synonym: "Наименование".into(),
                },
                InputFieldDef {
                    name: "Код".into(),
                    synonym: "Код".into(),
                },
                InputFieldDef {
                    name: "Артикул".into(),
                    synonym: "Артикул товара".into(),
                },
            ]
        );

        // `{0, ...}` payloads and an all-zero flag decode to false/empty.
        let mut bare = vec!["0".to_string(); CatalogHeader::MIN_FIELDS];
        bare[0] = "56".into();
        bare[1] = old_desc_v8(cat_guid, "СтарыйСправочник", "Старый справочник");
        bare[CatalogHeader::HIERARCHICAL_INDEX] = "0".into();
        let bare_value = parse(&format!(r#"{{1,{{{}}},0}}"#, bare.join(",")));
        let bare = CatalogHeader::decode(&bare_value).expect("catalog header");
        assert_eq!(bare.hierarchical(), Some(false));
        assert!(bare.owners(&meta).is_empty());
        assert!(bare.based_on(&meta).is_empty());
        assert!(bare.input_fields().is_empty());
        assert_eq!(bare.descriptor().unwrap().name, "СтарыйСправочник");
    }

    #[test]
    fn decodes_document_header_golden_fixture() {
        let doc_guid = "10000000-0000-0000-0000-000000000004";
        let base_guid = "10000000-0000-0000-0000-000000000003";
        let reg_guid = "10000000-0000-0000-0000-000000000005";
        let attr_guid = "10000000-0000-0000-0000-000000000008";
        let attr_desc = desc_v8(attr_guid, "Контрагент", "Контрагент документа");

        let mut header = vec!["0".to_string(); DocumentHeader::MIN_FIELDS];
        header[0] = "40".into();
        header[1] = desc_v8(doc_guid, "ДокументТест", "Документ тест");
        header[DocumentHeader::BASED_ON_INDEX] = ref_list(&[base_guid]);
        header[DocumentHeader::REGISTERS_INDEX] = ref_list(&[reg_guid]);
        header[DocumentHeader::INPUT_FIELDS_INDEX] = input_fields_wrapper(&[
            input_field(-3),
            input_field(-2),
            input_field_ref(attr_guid),
        ]);
        let value = parse(&format!(
            r#"{{1,{{{}}},0,{attr_desc}}}"#,
            header.join(",")
        ));

        let decoded = DocumentHeader::decode(&value).expect("document header");
        assert_eq!(decoded.header_code(), Some(40));
        assert_eq!(decoded.raw().len(), 30);
        assert_eq!(decoded.descriptor().unwrap().name, "ДокументТест");

        let meta: MetadataIndex = HashMap::from([
            (
                base_guid.to_string(),
                (56, "ОснованиеТест".to_string(), "Основание тест".to_string()),
            ),
            (
                reg_guid.to_string(),
                (28, "РегистрТест".to_string(), "Регистр тест".to_string()),
            ),
        ]);
        assert_eq!(decoded.based_on(&meta).len(), 1);
        assert_eq!(decoded.based_on(&meta)[0].name, "ОснованиеТест");
        assert_eq!(
            decoded.registers(&meta),
            vec![MetadataRef {
                guid: reg_guid.into(),
                kind_code: 28,
                name: "РегистрТест".into(),
                synonym: "Регистр тест".into(),
            }]
        );
        assert_eq!(
            decoded.input_fields(),
            vec![
                InputFieldDef {
                    name: "Наименование".into(),
                    synonym: "Наименование".into(),
                },
                InputFieldDef {
                    name: "Номер".into(),
                    synonym: "Номер".into(),
                },
                InputFieldDef {
                    name: "Контрагент".into(),
                    synonym: "Контрагент документа".into(),
                },
            ]
        );
    }

    #[test]
    fn decodes_sequence_header_golden_fixture_and_rejects_other_class14_shapes() {
        let seq_guid = "10000000-0000-0000-0000-000000000009";
        let doc_a = "10000000-0000-0000-0000-00000000000a";
        let doc_b = "10000000-0000-0000-0000-00000000000b";
        let group_atom = "40000000-0000-0000-0000-000000000001";
        let seq_header = format!(
            r#"{{14,{group_atom},{group_atom},{group_atom},{group_atom},{{2,{},{{Pattern,{{B}}}}}},{{0,2,{},{}}},0}}"#,
            desc_v8(seq_guid, "ПоследовательностьТест", "Последовательность тест"),
            ref_payload_guid(doc_b),
            ref_payload_guid(doc_a),
        );
        let value = parse(&format!(r#"{{1,{seq_header},0}}"#));

        let decoded = SequenceHeader::decode(&value).expect("sequence header");
        assert_eq!(decoded.guid(), seq_guid);
        assert_eq!(decoded.name(), "ПоследовательностьТест");
        assert_eq!(decoded.synonym(), "Последовательность тест");
        assert_eq!(
            decoded.descriptor(),
            &NamedDesc {
                guid: seq_guid.into(),
                name: "ПоследовательностьТест".into(),
                synonym: "Последовательность тест".into(),
            }
        );
        // Content field h[6] is sorted and deduplicated. Like the previous
        // positional extractor it gathers every GUID token, including the
        // reference type atom 157fa490-... in each payload.
        assert_eq!(
            decoded.content_guids(),
            vec![
                doc_a.to_string(),
                doc_b.to_string(),
                "157fa490-4ce9-11d4-9415-008048da11f9".to_string(),
            ]
        );

        // Older/demo descriptor shape inside the same sequence header.
        let old_header = format!(
            r#"{{14,{group_atom},{group_atom},{group_atom},{group_atom},{{2,{},{{Pattern,{{B}}}}}},{{0,1,{}}},0}}"#,
            old_desc_v8(seq_guid, "ПоследовательностьСтарая", "Старая"),
            ref_payload_guid(doc_a),
        );
        let old_value = parse(&format!(r#"{{1,{old_header},0}}"#));
        let old = SequenceHeader::decode(&old_value).expect("old sequence header");
        assert_eq!(old.synonym(), "Старая");
        assert_eq!(
            old.content_guids(),
            vec![
                doc_a.to_string(),
                "157fa490-4ce9-11d4-9415-008048da11f9".to_string(),
            ]
        );

        // Class 14 with a non-sequence shape (a constant-like header) is rejected.
        let mut const_header = vec!["0".to_string(); SequenceHeader::MIN_FIELDS];
        const_header[0] = "14".into();
        const_header[1] = desc_v8(seq_guid, "Константа", "Константа");
        let const_value = parse(&format!(r#"{{1,{{{}}},0}}"#, const_header.join(",")));
        assert_eq!(
            SequenceHeader::decode(&const_value).unwrap_err(),
            HeaderError::UnexpectedFieldShape {
                field: "sequence type"
            }
        );

        // Wrong class code is reported.
        let wrong = parse(r#"{1,{21,0,0,0,0,{2},{0}},0}"#);
        assert!(matches!(
            SequenceHeader::decode(&wrong),
            Err(HeaderError::WrongHeaderClass { expected: 14, .. })
        ));

        // Sequence without a descriptor is reported.
        let no_desc = format!(
            r#"{{1,{{14,{group_atom},{group_atom},{group_atom},{group_atom},{{2,0,{{Pattern,{{B}}}}}},{{0,0}}}},0}}"#
        );
        let no_desc_value = parse(&no_desc);
        assert_eq!(
            SequenceHeader::decode(&no_desc_value).unwrap_err(),
            HeaderError::MissingDescriptor
        );
    }

    #[test]
    fn decodes_new_class6_sequence_and_rejects_new_filter_criterion_class14() {
        let seq_guid = "10000000-0000-0000-0000-000000000019";
        let doc_a = "10000000-0000-0000-0000-00000000001a";
        let doc_b = "10000000-0000-0000-0000-00000000001b";
        let reg_guid = "10000000-0000-0000-0000-00000000001c";
        let group_atom = "40000000-0000-0000-0000-000000000001";
        // New 8.3 layout seen in UATPro/BP:
        // {1,[6, guid x6, {0, desc}, {0,N,content...}, {0,1,{...}},0,1],1,{tag,...}}
        let seq_desc = desc_v8(seq_guid, "ПоследовательностьНовая", "Новая последовательность");
        let content_a = ref_payload_guid(doc_a);
        let content_b = ref_payload_guid(doc_b);
        let reg_payload = ref_payload_guid(reg_guid);
        let new_header = format!(
            "{{6,{g},{g},{g},{g},{g},{g},{{0,{seq_desc}}},{{0,2,{content_a},{content_b}}},{{0,1,{reg_payload}}},0,1}}",
            g = group_atom,
        );
        let value = parse(&format!(
            "{{1,{new_header},1,{{437488c0-35e2-11d6-a3c7-0050bae0a776,0}}}}"
        ));
        let decoded = SequenceHeader::decode(&value).expect("new class 6 sequence");
        assert_eq!(decoded.kind_code(), 6);
        assert_eq!(decoded.guid(), seq_guid);
        assert_eq!(decoded.name(), "ПоследовательностьНовая");
        assert_eq!(
            decoded.content_guids(),
            vec![
                doc_a.to_string(),
                doc_b.to_string(),
                "157fa490-4ce9-11d4-9415-008048da11f9".to_string(),
            ]
        );

        // A role-shaped class 6 file (too short / no sequence content) is
        // not a sequence.
        let role_desc = desc_v8(seq_guid, "Роль", "Роль");
        let role = parse(&format!("{{1,{{6,{role_desc}}},0}}"));
        assert!(SequenceHeader::decode(&role).is_err());

        // New-format FilterCriterion also uses class 14 with top-level
        // collections and a reference-typed pattern list; reject it.
        let filter_desc = desc_v8(seq_guid, "СвязанныеДокументы", "Связанные документы");
        let filter_content = ref_payload_guid(doc_a);
        let filter_text = r##"{1,{14,G,G,G,G,{2,DESC,{Pattern,{"#",11111111-1111-1111-1111-111111111111}}},{0,1,CONTENT}},0,0,{0},{0}}"##
            .replace("G", group_atom)
            .replace("DESC", &filter_desc)
            .replace("CONTENT", &filter_content);
        let filter = parse(&filter_text);
        assert!(matches!(
            SequenceHeader::decode(&filter),
            Err(HeaderError::UnexpectedFieldShape { .. })
        ));
    }

    #[test]
    fn decodes_class2_template_and_functional_option_headers() {
        let template_guid = "bbbbbbbb-0000-0000-0000-000000000002";
        let option_guid = "cccccccc-0000-0000-0000-000000000003";
        let template = parse(&format!(
            r#"{{1,{{2,0,{}}},0}}"#,
            desc_v8(template_guid, "ПФ_MXL_ПлатежноеТребование", "Платежное требование")
        ));
        let option = parse(&format!(
            r##"{{1,{{2,{},"parent",{{0,1,{{"#",3ea29ea5-66f6-4e3b-8595-d8940db766a2,{{0,{{"#",157fa490-4ce9-11d4-9415-008048da11f9,{{1,aaaaaaaa-0000-0000-0000-000000000001}}}}}}}}}},1}},0}}"##,
            desc_v8(
                option_guid,
                "ИспользоватьПлатежныеТребования",
                "Использовать платежные требования"
            )
        ));

        let template_header = Class2Header::decode(&template).expect("template");
        assert!(template_header.is_template());
        assert!(!template_header.is_functional_option());
        assert_eq!(
            template_header.desc(),
            &NamedDesc {
                guid: template_guid.into(),
                name: "ПФ_MXL_ПлатежноеТребование".into(),
                synonym: "Платежное требование".into(),
            }
        );

        let option_header = Class2Header::decode(&option).expect("functional option");
        assert!(option_header.is_functional_option());
        assert!(!option_header.is_template());
        assert_eq!(
            option_header.desc(),
            &NamedDesc {
                guid: option_guid.into(),
                name: "ИспользоватьПлатежныеТребования".into(),
                synonym: "Использовать платежные требования".into(),
            }
        );

        // Malformed / other-class payloads are not misclassified.
        assert!(Class2Header::decode(&parse("{}")).is_none());
        assert!(Class2Header::decode(&parse("{2,{2,0}}")).is_none());
        assert!(Class2Header::decode(&parse("{1,{3,0,{}}}")).is_none());
        assert!(Class2Header::decode(&parse("{1,{2,0}}")).is_none());
        assert!(Class2Header::decode(&parse("{1,{2,{}}}")).is_none());
        assert!(Class2Header::decode(&parse("{1,{2,0,{}}}")).is_none());
    }

    #[test]
    fn decodes_class2_dcs_template_header() {
        let guid = "bbbbbbbb-0000-0000-0000-000000000006";
        let value = parse(&format!(
            r#"{{1,{{2,6,{}}},0}}"#,
            desc_v8(
                guid,
                "ОсновнаяСхемаКомпоновкиДанных",
                "Основная схема компоновки данных"
            )
        ));
        let header = Class2Header::decode(&value).expect("DCS template header");
        assert!(matches!(header, Class2Header::DcsTemplate(_)));
        assert!(header.is_template());
        assert!(header.is_dcs_template());
        assert!(!header.is_mxl_template());
        assert!(!header.is_functional_option());
        assert_eq!(header.desc().guid, guid);
        assert_eq!(header.desc().name, "ОсновнаяСхемаКомпоновкиДанных");
        assert_eq!(
            header.desc().synonym,
            "Основная схема компоновки данных"
        );

        // `[2, 6, ...]` without a valid named descriptor is not a template.
        assert!(Class2Header::decode(&parse("{1,{2,6,0},0}")).is_none());
        assert!(Class2Header::decode(&parse("{1,{2,6,{}},0}")).is_none());
    }

    #[test]
    fn parses_role_rights_golden_fixture_with_typed_entries() {
        let doc_guid = "10000000-0000-0000-0000-000000000004";
        let right_read = "20000000-0000-0000-0000-000000000001";
        let right_denied = "20000000-0000-0000-0000-000000000002";
        let right_update = "20000000-0000-0000-0000-000000000003";
        let rights_group = "30000000-0000-0000-0000-000000000001";
        // Uppercase GUIDs in the payload must be stored lower-case, and a
        // duplicate granted right must be collapsed.
        let value = parse(&format!(
            r#"{{10,{{1,{{{{1,{doc_guid},0,0}},{{0,{rights_group},1,{right_read},1,{right_denied},-1,{right_update},1,{right_read},1}}}}}},{{0}},4294967295,1,0,4294967295}}"#
        ));

        let file = parse_role_rights(&value);
        assert_eq!(file, RoleRightsFile::parse(&value));
        assert!(!file.is_empty());
        assert_eq!(
            file.entries(),
            &[RoleRightsEntry {
                object_guid: doc_guid.into(),
                granted_rights: vec![RightGuid::new(right_read), RightGuid::new(right_update)],
            }]
        );
        assert_eq!(file.entries()[0].granted_rights[0].as_str(), right_read);
        assert_eq!(file.entries()[0].granted_rights[0].to_string(), right_read);

        // Entry with no granted right is omitted.
        let none_granted = parse(&format!(
            r#"{{10,{{1,{{{{1,{doc_guid},0,0}},{{0,{rights_group},1,{right_read},-1}}}}}},{{0}},4294967295}}"#
        ));
        assert!(RoleRightsFile::parse(&none_granted).is_empty());
    }

    #[test]
    fn decodes_role_rights_rls_expressions_and_templates() {
        let doc_guid = "10000000-0000-0000-0000-000000000004";
        let right_read = "20000000-0000-0000-0000-000000000001";
        let rights_group = "30000000-0000-0000-0000-000000000001";
        let rls_read = "1c87578f-9e09-4ec0-a991-5629c87b1588";
        let rls_update = "287b74b8-3a66-4a76-ba27-4f1f6a93770e";
        let rls_insert = "33200740-82b0-4de7-8556-d3fb25ca4328";
        let param_guid = "d0634a8e-676f-4f49-9a38-7cb80cfa9fdf";
        let subst = |text: &str| {
            text.replace("@DOC@", doc_guid)
                .replace("@READ@", right_read)
                .replace("@GROUP@", rights_group)
                .replace("@RLSREAD@", rls_read)
                .replace("@RLSUPDATE@", rls_update)
                .replace("@RLSINSERT@", rls_insert)
                .replace("@PARAM@", param_guid)
                .replace("@BAD@", "not-a-guid")
        };
        // Right pairs start at index 2 when the RLS flag (index 0) is 1 and
        // index 1 carries the pair count; old grant extraction starts at
        // index 3, so the leading group/right pair is skipped as before.
        let value = parse(&subst(
            r#"{10,{1,{{1,@DOC@,0,0},{1,2,@GROUP@,1,@READ@,1,3,{@RLSREAD@,{1,{1,"ГДЕ Автор = &ТекущийПользователь",0}}},{@RLSUPDATE@,{2,{1,"",0},{1,"ГДЕ ЛОЖЬ",1,{{0},{0,@PARAM@}}}}},{@RLSINSERT@,{0}}}}},{2,{"ДляОбъекта(ПолеОбъекта)","// template body"},{"ПоЗначениям","// values body"}},4294967295,1,0,4294967295}"#,
        ));

        let file = parse_role_rights(&value);
        assert_eq!(
            file.entries(),
            &[RoleRightsEntry {
                object_guid: doc_guid.into(),
                granted_rights: vec![RightGuid::new(right_read)],
            }]
        );
        assert_eq!(
            file.restrictions(),
            &[
                RoleRightsRestriction {
                    object_guid: doc_guid.into(),
                    right_guid: rls_read.into(),
                    expression: "ГДЕ Автор = &ТекущийПользователь".into(),
                },
                RoleRightsRestriction {
                    object_guid: doc_guid.into(),
                    right_guid: rls_update.into(),
                    expression: "ГДЕ ЛОЖЬ".into(),
                },
            ]
        );
        assert_eq!(
            file.restrictions_for_object(&doc_guid.to_uppercase()).len(),
            2
        );
        assert!(file
            .restrictions_for_object("99999999-9999-9999-9999-999999999999")
            .is_empty());
        assert_eq!(
            file.templates(),
            &[
                RoleRlsTemplate {
                    signature: "ДляОбъекта(ПолеОбъекта)".into(),
                    name: "ДляОбъекта".into(),
                    params: vec!["ПолеОбъекта".into()],
                    body: "// template body".into(),
                },
                RoleRlsTemplate {
                    signature: "ПоЗначениям".into(),
                    name: "ПоЗначениям".into(),
                    params: Vec::new(),
                    body: "// values body".into(),
                },
            ]
        );

        assert_eq!(
            rls_template_refs(
                "#Если &Условие #Тогда\r\n#ДляОбъекта(\"\")\r\n#ПоЗначениям(\"x\")\r\n#ОграничениеRLSЧтение()\r\n#ПоЗначениям(\"y\")\r\n#КонецЕсли"
            ),
            vec![
                "ДляОбъекта".to_string(),
                "ПоЗначениям".to_string(),
                "ОграничениеRLSЧтение".to_string(),
            ]
        );
        assert!(rls_template_refs("ГДЕ Автор = &ТекущийПользователь").is_empty());

        // Malformed RLS tails are tolerated: wrong counts, non-GUID keys,
        // non-list records and truncated expressions never panic.
        for text in [
            // Flag 1 with no tail at all.
            r#"{10,{1,{{1,@DOC@,0,0},{1,1,@GROUP@,1}}}}"#.to_string(),
            // Flag 0 with an odd trailing right GUID.
            r#"{10,{1,{{1,@DOC@,0,0},{0,@GROUP@,1,@RLSREAD@}}}}"#.to_string(),
            // Count larger than the block and garbage tail items.
            r#"{10,{1,{{1,@DOC@,0,0},{1,99,@GROUP@,1,3,{@BAD@,{1,{1,"x",0}}},{@RLSREAD@,"not-a-list"},{@RLSREAD@,{1,42}}}}}}"#
                .to_string(),
            // Non-numeric tail count and truncated nested records.
            r#"{10,{1,{{1,@DOC@,0,0},{1,1,@GROUP@,1,"junk",{@RLSREAD@,{1,{1,"ok",0}}}}}}}"#
                .to_string(),
        ] {
            let text = subst(&text);
            let parsed = RoleRightsFile::parse(&parse(&text));
            assert!(
                parsed.restrictions().iter().all(|r| r.expression == "ok"),
                "text: {text}"
            );
        }
        let malformed_templates = parse(
            r#"{10,{1,{{1,00000000-0000-0000-0000-000000000004},{0}}},{1,{42,"body"},{"OnlyName"}}}"#,
        );
        assert!(RoleRightsFile::parse(&malformed_templates)
            .templates()
            .is_empty());
        let wrong_shape_rls = parse(&subst(
            r#"{10,{1,{{1,@DOC@,0,0},{1,1,@GROUP@,1,2,{@RLSREAD@,{1,{1,"x",0}}},{@RLSUPDATE@,{1,{"no-first-number","y"}}}}}},{0}}"#,
        ));
        let wrong = RoleRightsFile::parse(&wrong_shape_rls);
        assert_eq!(wrong.restrictions().len(), 2);
        assert_eq!(wrong.restrictions()[0].expression, "x");
        assert_eq!(wrong.restrictions()[1].expression, "y");
    }

    #[test]
    fn malformed_and_truncated_headers_return_errors_without_panicking() {
        let empty = parse("{}");
        assert_eq!(
            CatalogHeader::decode(&empty).unwrap_err(),
            HeaderError::NotMetadataRecord
        );
        assert_eq!(
            DocumentHeader::decode(&empty).unwrap_err(),
            HeaderError::NotMetadataRecord
        );
        assert_eq!(
            SequenceHeader::decode(&empty).unwrap_err(),
            HeaderError::NotMetadataRecord
        );

        let no_header = parse("{1}");
        assert_eq!(
            CatalogHeader::decode(&no_header).unwrap_err(),
            HeaderError::HeaderNotList
        );
        let header_not_list = parse("{1,0,0}");
        assert_eq!(
            CatalogHeader::decode(&header_not_list).unwrap_err(),
            HeaderError::HeaderNotList
        );

        let empty_header = parse("{1,{},0}");
        assert_eq!(
            CatalogHeader::decode(&empty_header).unwrap_err(),
            HeaderError::HeaderTooShort {
                expected: 1,
                actual: 0
            }
        );

        let short_catalog = parse("{1,{56,0},0}");
        assert_eq!(
            CatalogHeader::decode(&short_catalog).unwrap_err(),
            HeaderError::HeaderTooShort {
                expected: CatalogHeader::MIN_FIELDS,
                actual: 2
            }
        );
        assert_eq!(
            DocumentHeader::decode(&short_catalog).unwrap_err(),
            HeaderError::HeaderTooShort {
                expected: DocumentHeader::MIN_FIELDS,
                actual: 2
            }
        );
        let short_doc = parse("{1,{40,0,0,0,0,0,0,0,0,0},0}");
        assert_eq!(
            DocumentHeader::decode(&short_doc).unwrap_err(),
            HeaderError::HeaderTooShort {
                expected: DocumentHeader::MIN_FIELDS,
                actual: 10
            }
        );
        let short_seq = parse("{1,{14,0,0,0,0},0}");
        assert_eq!(
            SequenceHeader::decode(&short_seq).unwrap_err(),
            HeaderError::HeaderTooShort {
                expected: SequenceHeader::MIN_FIELDS,
                actual: 5
            }
        );

        // A full-length header with damaged field shapes still decodes and
        // yields empty/None accessors without panicking.
        let mut damaged = vec!["{}".to_string(); CatalogHeader::MIN_FIELDS];
        damaged[0] = "56".into();
        damaged[1] = "\"not-a-desc\"".into();
        damaged[CatalogHeader::OWNERS_INDEX] = "0".into();
        damaged[CatalogHeader::BASED_ON_INDEX] = "true".into();
        damaged[CatalogHeader::HIERARCHICAL_INDEX] = "\"yes\"".into();
        damaged[CatalogHeader::INPUT_FIELDS_INDEX] = "{1,0}".into();
        let damaged = parse(&format!(r#"{{1,{{{}}},0}}"#, damaged.join(",")));
        let header = CatalogHeader::decode(&damaged).expect("shape is valid");
        assert!(header.descriptor().is_none());
        assert!(header.owners(&MetadataIndex::new()).is_empty());
        assert!(header.based_on(&MetadataIndex::new()).is_empty());
        assert_eq!(header.hierarchical(), None);
        assert!(header.input_fields().is_empty());

        // Every malformed role rights payload is tolerated.
        for text in [
            "{}",
            "{10}",
            "{10,{}}",
            "{10,{1,0}}",
            "{10,{1,{1,0}}}",
            "{10,{1,{{1,00000000-0000-0000-0000-000000000001}}}}",
            "{10,{1,{{1,00000000-0000-0000-0000-000000000001},0}}}",
            "{10,{1,{{1,00000000-0000-0000-0000-000000000001},{0,30000000-0000-0000-0000-000000000001,1}}}}",
            "{10,{2,{{1,00000000-0000-0000-0000-000000000001}},0}}",
            "{1,0,0}",
        ] {
            let value = parse(text);
            assert!(RoleRightsFile::parse(&value).is_empty(), "text: {text}");
        }
        let missing_value = parse(
            "{10,{1,{{1,00000000-0000-0000-0000-000000000001},{0,30000000-0000-0000-0000-000000000001,1,20000000-0000-0000-0000-000000000001}}}}",
        );
        assert!(RoleRightsFile::parse(&missing_value).is_empty());

        // Class 2 decoder never panics on malformed nested data.
        for text in [
            "{}",
            "{1}",
            "{1,0,0}",
            "{1,{2},0}",
            "{1,{2,0},0}",
            "{1,{2,{}},0}",
            "{1,{2,0,0,0},0}",
            "{1,{2,{1,2,3}},0}",
        ] {
            assert!(Class2Header::decode(&parse(text)).is_none(), "text: {text}");
        }
    }

    #[test]
    fn decodes_document_posting_and_number_auto_flags() {
        let doc_guid = "10000000-0000-0000-0000-000000000004";
        let mut header = vec!["0".to_string(); DocumentHeader::MIN_FIELDS];
        header[0] = "40".into();
        header[1] = desc_v8(doc_guid, "ДокументТест", "Документ тест");
        header[DocumentHeader::NUMBER_TYPE_INDEX] = "1".into();
        header[DocumentHeader::NUMBER_LENGTH_INDEX] = "11".into();
        header[DocumentHeader::NUMBER_PERIODICITY_INDEX] = "1".into();
        header[DocumentHeader::CHECK_UNIQUE_INDEX] = "1".into();
        header[DocumentHeader::NUMBER_AUTO_INDEX] = "1".into();
        // h[19] = 0 means Posting Allow; h[19] = 1 means Deny (verified on
        // InfoBaseClone through 1C configurator XML dumps).
        header[DocumentHeader::POSTING_INDEX] = "0".into();
        header[DocumentHeader::REGISTER_RECORDS_DELETION_INDEX] = "2".into();
        header[DocumentHeader::REAL_TIME_POSTING_INDEX] = "0".into();
        let allowed = parse(&format!("{{1,{{{}}},0}}", header.join(",")));
        let allowed = DocumentHeader::decode(&allowed).expect("document header");
        assert_eq!(allowed.posting(), Some(true));
        assert_eq!(allowed.number_auto(), Some(true));
        assert_eq!(allowed.check_unique(), Some(true));
        assert_eq!(allowed.number_length(), Some(11));
        assert_eq!(allowed.number_type_is_string(), Some(true));

        header[DocumentHeader::NUMBER_TYPE_INDEX] = "0".into();
        header[DocumentHeader::CHECK_UNIQUE_INDEX] = "0".into();
        header[DocumentHeader::NUMBER_AUTO_INDEX] = "0".into();
        header[DocumentHeader::POSTING_INDEX] = "1".into();
        let denied = parse(&format!("{{1,{{{}}},0}}", header.join(",")));
        let denied = DocumentHeader::decode(&denied).expect("document header");
        assert_eq!(denied.posting(), Some(false));
        assert_eq!(denied.number_auto(), Some(false));
        assert_eq!(denied.check_unique(), Some(false));
        assert_eq!(denied.number_type_is_string(), Some(false));

        // Missing/non-numeric flag slots yield None rather than a panic.
        let mut damaged = vec!["{}".to_string(); DocumentHeader::MIN_FIELDS];
        damaged[0] = "40".into();
        damaged[1] = desc_v8(doc_guid, "ДокументТест", "Документ тест");
        damaged[DocumentHeader::POSTING_INDEX] = "\"yes\"".into();
        damaged[DocumentHeader::NUMBER_AUTO_INDEX] = "{}".into();
        damaged[DocumentHeader::NUMBER_LENGTH_INDEX] = "-1".into();
        let damaged = parse(&format!("{{1,{{{}}},0}}", damaged.join(",")));
        let damaged = DocumentHeader::decode(&damaged).expect("document header");
        assert_eq!(damaged.posting(), None);
        assert_eq!(damaged.number_auto(), None);
        assert_eq!(damaged.number_length(), None);
    }

    #[test]
    fn decodes_common_form_header_shapes_and_rejects_web_services_and_class13() {
        let wrapped_guid = "10000000-0000-0000-0000-000000000041";
        let direct_guid = "10000000-0000-0000-0000-000000000042";
        let desc = |guid: &str, name: &str, syn: &str| {
            format!(
                r#"{{1,{{0,0,{guid}}},"{name}",{{1,"ru","{syn}"}},"",0,0}}"#
            )
        };
        // Accounting shape: class 4 with form record tag 12 wrapping the desc.
        let wrapped = parse(
            &r##"{1,{4,{12,DESC,0,1,{2,{"#",1708fdaa-cbce-4289-b373-07a5a74bee91,1}}},{0},{0},1},0}"##
                .replace(
                    "DESC",
                    &desc(
                        wrapped_guid,
                        "ДополнительноеОписание",
                        "Дополнительное описание",
                    ),
                ),
        );
        let header = CommonFormHeader::decode(&wrapped).expect("wrapped common form");
        assert_eq!(header.guid(), wrapped_guid);
        assert_eq!(header.name(), "ДополнительноеОписание");
        assert_eq!(header.synonym(), "Дополнительное описание");
        assert_eq!(header.form_tag(), Some(12));
        assert_eq!(header.raw().len(), 5);

        // Direct descriptor shape ({1,{4,{1,{0,0,guid},...},0},0}).
        let direct = parse(
            &r#"{1,{4,DESC,0},0}"#.replace(
                "DESC",
                &desc(direct_guid, "ФормаСпискаОтчетов", "Форма списка отчетов"),
            ),
        );
        let header = CommonFormHeader::decode(&direct).expect("direct common form");
        assert_eq!(header.guid(), direct_guid);
        assert_eq!(header.name(), "ФормаСпискаОтчетов");
        assert_eq!(header.synonym(), "Форма списка отчетов");
        assert_eq!(header.form_tag(), None);
        assert_eq!(header.raw().len(), 3);

        // Empty/absent synonym falls back to the name (real AccBase shape).
        let empty_syn = parse(
            &r#"{1,{4,{1,{0,0,DIRECT},"ФормаБезСинонима",{0},"",0,0},0},0}"#
                .replace("DIRECT", direct_guid),
        );
        let header = CommonFormHeader::decode(&empty_syn).expect("empty synonym");
        assert_eq!(header.synonym(), "ФормаБезСинонима");

        // Class 4 with a URL string at header[1] is a web service on real
        // bases, not a common form.
        let ws_guid = "10000000-0000-0000-0000-000000000043";
        let web_service = parse(
            &r#"{1,{4,"http://www.1c.ru/SSL/MessageExchange",DESC,{0,0},"messageexchange.1cws",{0},0,20},1,{36186084-c23a-43bd-876c-a3a8ba1a9622,0}}"#
                .replace("DESC", &desc(ws_guid, "MessageExchange", "Message exchange")),
        );
        assert_eq!(
            CommonFormHeader::decode(&web_service).unwrap_err(),
            HeaderError::UnexpectedFieldShape {
                field: "common form descriptor"
            }
        );

        // Direct legacy class 13 is object-form metadata (form_metadata_desc),
        // not a common form.
        let direct13 = parse(
            &r#"{1,{13,{3,{1,0,DIRECT},"ФормаВыбора",{1,"ru","Форма выбора"},"",0,0},0,1},0}"#
                .replace("DIRECT", direct_guid),
        );
        assert!(matches!(
            CommonFormHeader::decode(&direct13),
            Err(HeaderError::WrongHeaderClass { expected: 4, .. })
        ));

        // Class 4 without a descriptor is reported, not silently accepted.
        let no_desc = parse("{1,{4,{0},0},0}");
        assert_eq!(
            CommonFormHeader::decode(&no_desc).unwrap_err(),
            HeaderError::MissingDescriptor
        );
    }

    #[test]
    fn classifies_class4_forms_templates_and_pictures_by_header_shape() {
        let guid = "10000000-0000-0000-0000-000000000051";
        let desc_tag3 = format!(
            r#"{{3,{{1,0,{guid}}},"Sample",{{1,"ru","Sample"}},"",0,0,00000000-0000-0000-0000-000000000000,0}}"#
        );
        // Common form: form record wrapper tag 12/13/14.
        let form = parse(&format!(
            r#"{{1,{{4,{{13,{desc_tag3},0,1,{{2,{{0}}}}}},{{0}},{{0}},0}},0}}"#
        ));
        let h = CommonFormHeader::decode(&form).expect("form");
        assert_eq!(h.kind(), CommonFormKind::Form);
        assert_eq!(h.form_tag(), Some(13));
        // Header length 3 with a direct descriptor is a common template
        // (`{4, desc, 0}`), even when the descriptor uses tag 1/2/3.
        let template = parse(&format!(r#"{{1,{{4,{desc_tag3},0}},0}}"#));
        let h = CommonFormHeader::decode(&template).expect("template");
        assert_eq!(h.kind(), CommonFormKind::Template);
        // Header length 4 with a direct descriptor is a common picture
        // (`{4, desc, 0, 0}`).
        let picture = parse(&format!(r#"{{1,{{4,{desc_tag3},0,0}},0}}"#));
        let h = CommonFormHeader::decode(&picture).expect("picture");
        assert_eq!(h.kind(), CommonFormKind::Picture);
        // Legacy direct tag-1 descriptor still decodes as a common form.
        let legacy = parse(&format!(
            r#"{{1,{{4,{{1,{{0,0,{guid}}},"Legacy",{{1,"ru","Legacy"}},"",0,0}},0}},0}}"#
        ));
        let h = CommonFormHeader::decode(&legacy).expect("legacy");
        assert_eq!(h.guid(), guid);
    }

    #[test]
    fn class2_decodes_other_templates_and_common_commands_separately() {
        let guid = "10000000-0000-0000-0000-000000000052";
        let desc = format!(
            r#"{{1,{{0,0,{guid}}},"Sample",{{1,"ru","Sample"}},"",0,0}}"#
        );
        // Numeric template kinds other than 0/6 are templates with their kind.
        for kind in [1_i64, 3, 4, 7, 9] {
            let value = parse(&format!("{{1,{{2,{kind},{desc}}},0}}"));
            let header = Class2Header::decode(&value).expect("other template");
            assert_eq!(header.template_kind(), Some(kind));
            assert!(header.is_template());
            assert!(!header.is_mxl_template());
            assert!(!header.is_dcs_template());
            assert!(!header.is_functional_option());
            assert!(!header.is_common_command());
        }
        // Functional option (5 header slots with content reference list).
        let option = parse(&format!(
            r##"{{1,{{2,{desc},"parent",{{0,1,{{"#",3ea29ea5-66f6-4e3b-8595-d8940db766a2,{{0,{{"#",157fa490-4ce9-11d4-9415-008048da11f9,{{1,aaaaaaaa-0000-0000-0000-000000000001}}}}}}}}}},1}},0}}"##
        ));
        let header = Class2Header::decode(&option).expect("functional option");
        assert!(header.is_functional_option());
        assert!(!header.is_common_command());
        // Real long common-command header (10 slots).
        let command = parse(&format!(
            r#"{{1,{{2,{desc},"","Command comment",0,0,7fcbaff8-835c-4502-9aeb-7c6cb26530d2,"Handler",3,15}},0}}"#
        ));
        let header = Class2Header::decode(&command).expect("common command");
        assert!(header.is_common_command());
        assert!(!header.is_functional_option());
        assert!(!header.is_template());
        assert_eq!(header.desc().name, "Sample");
        // Compact common-command record (2 header slots, nested descriptor).
        let compact = parse(&format!(
            r#"{{1,{{2,{{0,{{2,{guid},aaaaaaaa-0000-0000-0000-000000000001}},{{7,{{3,0,{{0}},"",-1,-1,1,0}},3,{{1,"ru","Open form"}},1,{{0,0,0}},0,{{1,{guid}}},{{"Pattern"}},{{0,{desc}}},0,0,0}}}}}},0}}"#
        ));
        let header = Class2Header::decode(&compact).expect("compact command");
        assert!(header.is_common_command());
        assert_eq!(header.desc().name, "Sample");
        assert!(!header.is_functional_option());
        // HTTP service (string h[1]) stays unknown instead of becoming an option.
        let http = parse(&format!(r#"{{1,{{2,"edi",{desc},2,20}},1,{{0,0}}}}"#));
        assert!(Class2Header::decode(&http).is_none());
    }

    #[test]
    fn sequence_header_decodes_old_class5_and_rejects_class5_constants() {
        let seq_guid = "10000000-0000-0000-0000-000000000061";
        let doc_guid = "10000000-0000-0000-0000-000000000062";
        let group = "40000000-0000-0000-0000-000000000001";
        let g = "40000000-0000-0000-0000-000000000001";
        let desc = format!(
            r#"{{0,{{0,0,{seq_guid}}},"OldSequence",{{1,"ru","Old sequence"}},""}}"#
        );
        let item = r##"{"#",157fa490-4ce9-11d4-9415-008048da11f9,{1,DOC}}"##.replace("DOC", doc_guid);
        let content = format!("{{0,1,{item}}}");
        let header = format!(
            "{{5,{g},{g},{g},{g},{g},{g},{{0,{desc}}},{content},{{0,0}},1,0}}"
        );
        let value = parse(&format!("{{1,{header},1,0}}"));
        let decoded = SequenceHeader::decode(&value).expect("old class5 sequence");
        assert_eq!(decoded.kind_code(), 5);
        assert_eq!(decoded.guid(), seq_guid);
        assert_eq!(decoded.name(), "OldSequence");
        assert!(decoded.content_guids().contains(&doc_guid.to_string()));

        // HRM 3.1 class 5 constant header (3 top slots, nested type container).
        let constant = parse(&format!(
            r#"{{1,{{5,{{27,{{2,{{2,{{1,0,{seq_guid}}},"Constant",{{1,"ru","Constant"}},""}},{{"Pattern",{{"S",150,1}}}}}},0,{{0}},{{0}},0,"",0,{{"U"}},{{"U"}},0,0,2,0,{{1,0}},{{3,0,0}},{{0,0}},0,{{0}},{{"S",""}},0,0,0}},{{3,9,0,0}}}},0}}"#
        ));
        assert!(SequenceHeader::decode(&constant).is_err());
    }
}
