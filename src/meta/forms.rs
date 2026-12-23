//! Real form layout metadata parsed from `CONFIG` streams (slice 1).
//!
//! Format findings verified on `InfoBaseClone/1Cv8.1CD` (8.3.8.0):
//! * Each form has two CONFIG rows: a small metadata stream named by the form
//!   GUID (`{1,{0,{13,{3,{1,0,<form guid>},"ФормаСписка",{1,"ru","Форма списка"},...}}}}`)
//!   and a layout stream named `<form guid>.0` (raw DEFLATE + BOM + V8 text).
//! * The `.0` layout top-level value is `{4, [form items], "", [form attributes],
//!   0, 0, [#base64 settings...], ...}`. Form items are nested V8 records
//!   (tags observed: 55 = table, 37 = field, 22 = group/context menu/command
//!   bar, 12 = extended tooltip, 5 = search/view/search-control auxiliary).
//! * Form attributes appear as records `[9, ..., "<name>", ..., ["Pattern",
//!   ["#", <type guid>]], ..., <main flag at index 11>, ...]`.
//! * No form module text, command definitions or event handlers were present
//!   in any CONFIG row of this infobase (all 16 non-empty rows are otherwise
//!   accounted for). The `#base64` blocks in `.0` decode to empty DynamicList
//!   settings XML (`DataParameterValues`/`Settings`), not element geometry.
//! * Element coordinates/sizes, titles and explicit data paths were not found
//!   in the `.0` V8 records; those fields are left `None` rather than invented.
//!
//! 8.3 accounting configuration: form metadata uses tag 12 (demo: 13) and the
//! accounting descriptor `{1,{0,0,guid},"Имя",...}`. Managed-form layouts start
//! with tag 3 (`{3,[root item],"#Область ...",[attributes],...}`), the root item
//! being one nested record (tag 49) rather than a list. Element tags observed
//! there: 22 group/command bar/context menu, 11 extended tooltip, 34 field.
//! 2 118 of 2 299 forms have a V8 `.0` layout; the rest have text (`MOXCEL`
//! templates), binary or no `.0`, so they are skipped. No form module text is
//! present in CONFIG.

use std::collections::HashMap;

use crate::meta::loader::V8Value;
use crate::meta::{Configuration, FormKind, ObjectKind};
use crate::storage::Cd1File;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormAttr {
    pub name: String,
    pub ty_hint: Option<String>,
    /// Observed main-attribute flag slot (index 11 in the attribute record:
    /// 1 for `Объект` item forms, 0 for `Список` list forms; modeled as `main`).
    pub main: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElementKindInfo {
    Field,
    Table,
    Button,
    Label,
    Group,
    ContextMenu,
    CommandBar,
    ExtendedTooltip,
    SearchString,
    ViewState,
    SearchControl,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LayoutElement {
    pub name: String,
    pub kind: ElementKindInfo,
    pub data_path: Option<String>,
    pub title: Option<String>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub w: Option<f64>,
    pub h: Option<f64>,
    pub parent: Option<String>,
    pub visible: Option<bool>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormCommandInfo {
    pub name: String,
    pub title: String,
    pub action: Option<String>,
    pub visible: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormEvent {
    pub name: String,
    pub handler: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FormLayout {
    pub name: String,
    pub object: String,
    pub kind: FormKind,
    pub title: Option<String>,
    pub attributes: Vec<FormAttr>,
    pub elements: Vec<LayoutElement>,
    pub commands: Vec<FormCommandInfo>,
    pub events: Vec<FormEvent>,
    pub module: String,
}

const DYNAMIC_LIST_TYPE_GUID: &str = "65abad24-838b-4987-8b35-ed9e2bd4d9c8";

struct FormFileInfo<'a> {
    name: String,
    title: String,
    layout: Option<&'a V8Value>,
}

fn token(value: &V8Value) -> Option<&str> {
    match value {
        V8Value::Atom(s) | V8Value::Str(s) => Some(s),
        _ => None,
    }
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

/// Named metadata descriptor. Two shapes occur: the demo/older
/// `{3,{1,0,<guid>},"Name",{1,"ru","Synonym"},...}` and the 8.3 accounting
/// `{1,{0,0,<guid>},"Name",{1,"ru","Synonym"},...}`. Both keep the GUID as the
/// last item of a small id list, the name at index 2 and the synonym at 3.
fn named_desc(value: &V8Value) -> Option<(String, String, String)> {
    let list = value.as_list()?;
    if list.len() < 4 {
        return None;
    }
    let ids = list[1].as_list()?;
    if ids.len() < 3 {
        return None;
    }
    let guid = token(ids.last()?)?.to_string();
    let name = list[2].as_str()?.to_string();
    if name.is_empty() {
        return None;
    }
    let synonym = parse_synonym(&list[3]).unwrap_or_else(|| name.clone());
    Some((guid, name, synonym))
}

fn find_named_desc(value: &V8Value) -> Option<(String, String, String)> {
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

/// `{1,{0,{13|12|14,<name descriptor>,...}}}`: tag 13 in the demo base and
/// UATPro, tag 12 in the 8.3 accounting configuration, tag 14 in HRM 3.1.
/// Real configurations also use a nested `{1,{1,{0,{<tag>,<desc>,...}}}}`
/// header (report/data processor forms) and a direct `{1,{13,<desc>,...}}`
/// header (business process forms).
fn form_metadata_desc(value: &V8Value) -> Option<(String, String, String)> {
    let top = value.as_list()?;
    if top.len() < 2 || top[0].as_f64() != Some(1.0) {
        return None;
    }
    let mut header = top[1].as_list()?;
    let mut unwrapped = 0;
    while header.first().and_then(|v| v.as_f64()) == Some(1.0) && unwrapped < 4 {
        header = header.get(1)?.as_list()?;
        unwrapped += 1;
    }
    if header.len() >= 2 && header[0].as_f64() == Some(0.0) {
        let inner = header[1].as_list()?;
        if inner.len() < 2 || !matches!(inner[0].as_f64(), Some(12.0) | Some(13.0) | Some(14.0)) {
            return None;
        }
        return named_desc(&inner[1]);
    }
    if header.len() >= 2 && header[0].as_f64() == Some(13.0) {
        return named_desc(&header[1]);
    }
    None
}

fn object_metadata_file(value: &V8Value) -> Option<(Option<ObjectKind>, String, Option<String>)> {
    let top = value.as_list()?;
    if top.len() < 3 || top[0].as_f64() != Some(1.0) {
        return None;
    }
    let header = top[1].as_list()?;
    let code = header.first().and_then(|v| v.as_f64());
    // Header codes 0/1/13 mark form metadata streams, not objects: code 0 is
    // the plain form descriptor, 1 the nested report/data-processor form
    // wrapper and 13 the direct legacy form header.
    if matches!(code, Some(0.0) | Some(1.0) | Some(13.0)) || form_metadata_desc(value).is_some() {
        return None;
    }
    let desc = header[1..].iter().find_map(find_named_desc)?;
    // Header slot 1 is the object type GUID referenced by form attribute
    // "Объект" (`CatalogObject` / `DocumentObject`); slot 3 is the ref type GUID.
    let object_type_guid = header.get(1).and_then(token).map(str::to_string);
    let kind = crate::meta::loader::kind_from_header_code(code.map(|n| n as i64));
    Some((kind, desc.1, object_type_guid))
}

fn load_config_v8_files(file: &Cd1File) -> Result<Vec<(String, V8Value)>, String> {
    // Reuse the loader's tolerant CONFIG decoding: the real configuration
    // mixes V8 metadata with XML forms, module sources and binary resources.
    Ok(
        crate::meta::loader::load_config_files(file)?
            .into_iter()
            .map(|f| (f.filename, f.value))
            .collect(),
    )
}

fn collect_form_refs(
    value: &V8Value,
    form_guids: &HashMap<String, FormFileInfo<'_>>,
    out: &mut Vec<String>,
    seen: &mut std::collections::HashSet<String>,
) {
    match value {
        V8Value::Atom(s) | V8Value::Str(s) => {
            let key = s.to_ascii_lowercase();
            if form_guids.contains_key(&key) && seen.insert(key.clone()) {
                out.push(key);
            }
        }
        V8Value::List(items) => {
            for item in items {
                collect_form_refs(item, form_guids, out, seen);
            }
        }
        _ => {}
    }
}

/// Describe a V8 type pattern (`{"Pattern", ...}`) into a readable hint.
fn describe_type_pattern(
    value: &V8Value,
    owner_type_guid: Option<&str>,
    owner_type_label: Option<&str>,
) -> Option<String> {
    let list = value.as_list()?;
    let spec = if list.first().and_then(|v| v.as_str()) == Some("Pattern") {
        list.get(1)?
    } else {
        value
    };
    let spec_list = spec.as_list()?;
    let code = spec_list.first().and_then(|v| v.as_str())?;
    match code {
        "#" => {
            let guid = spec_list.get(1).and_then(token)?;
            if guid.eq_ignore_ascii_case(DYNAMIC_LIST_TYPE_GUID) {
                return Some("DynamicList".to_string());
            }
            if owner_type_guid
                .map(|g| g.eq_ignore_ascii_case(guid))
                .unwrap_or(false)
            {
                return Some(owner_type_label.unwrap_or("Object").to_string());
            }
            Some(format!("#{}", guid))
        }
        "S" => {
            let len = spec_list.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0) as u32;
            if len > 0 {
                Some(format!("String({})", len))
            } else {
                Some("String".to_string())
            }
        }
        "N" => {
            let len = spec_list.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0) as u32;
            Some(format!("Number({})", len))
        }
        "B" | "L" => Some("Boolean".to_string()),
        "D" | "T" => Some("Date".to_string()),
        other => Some(other.to_string()),
    }
}

fn collect_form_attributes(
    value: &V8Value,
    owner_type_guid: Option<&str>,
    owner_type_label: Option<&str>,
    out: &mut Vec<FormAttr>,
) {
    let V8Value::List(items) = value else {
        return;
    };
    if items.len() >= 6
        && items[0].as_f64() == Some(9.0)
        && items[1].as_list().is_some()
        && items[4].as_list().is_some()
    {
        if let Some(name) = items[3].as_str() {
            let ty_hint = describe_type_pattern(
                &items[5],
                owner_type_guid,
                owner_type_label,
            );
            let main = items.get(11).and_then(|v| v.as_f64()) == Some(1.0);
            out.push(FormAttr {
                name: name.to_string(),
                ty_hint,
                main,
            });
            return;
        }
    }
    for item in items {
        collect_form_attributes(item, owner_type_guid, owner_type_label, out);
    }
}

fn classify_element(tag: i64, name: &str) -> ElementKindInfo {
    match tag {
        55 => ElementKindInfo::Table,
        37 | 34 => ElementKindInfo::Field,
        11 => {
            if name.ends_with("ExtendedTooltip") || name.ends_with("РасширеннаяПодсказка") {
                ElementKindInfo::ExtendedTooltip
            } else {
                ElementKindInfo::Unknown(format!("Tag{}", tag))
            }
        }
        22 => {
            if name.ends_with("КонтекстноеМеню") {
                ElementKindInfo::ContextMenu
            } else if name.ends_with("КоманднаяПанель") {
                ElementKindInfo::CommandBar
            } else {
                ElementKindInfo::Group
            }
        }
        12 => {
            if name.ends_with("РасширеннаяПодсказка") {
                ElementKindInfo::ExtendedTooltip
            } else {
                ElementKindInfo::Unknown(format!("Tag{}", tag))
            }
        }
        5 => {
            if name.ends_with("СтрокаПоиска") {
                ElementKindInfo::SearchString
            } else if name.ends_with("СостояниеПросмотра") {
                ElementKindInfo::ViewState
            } else if name.ends_with("УправлениеПоиском") {
                ElementKindInfo::SearchControl
            } else {
                ElementKindInfo::Unknown(format!("Tag{}", tag))
            }
        }
        _ => ElementKindInfo::Unknown(format!("Tag{}", tag)),
    }
}

fn element_record(items: &[V8Value]) -> Option<(i64, String)> {
    if items.len() < 7 {
        return None;
    }
    let tag_num = items[0].as_f64()?;
    if !tag_num.is_finite() || tag_num.fract() != 0.0 {
        return None;
    }
    let tag = tag_num as i64;
    if items[1].as_list().is_none() {
        return None;
    }
    // Tag 55 stores its name at index 5 (e.g. "Список", "Товары"); the other
    // observed element tags store it at index 6.
    let name = if tag == 55 {
        items.get(5).and_then(|v| v.as_str())?
    } else {
        items.get(6).and_then(|v| v.as_str())?
    };
    if name.is_empty() || name == "Pattern" {
        return None;
    }
    Some((tag, name.to_string()))
}

fn collect_layout_elements(
    value: &V8Value,
    parent: Option<&str>,
    out: &mut Vec<LayoutElement>,
) {
    let V8Value::List(items) = value else {
        return;
    };
    if let Some((tag, name)) = element_record(items) {
        out.push(LayoutElement {
            name: name.clone(),
            kind: classify_element(tag, &name),
            // Not found as explicit strings in the .0 V8 records.
            data_path: None,
            title: None,
            // Positions/sizes are not present in these managed form streams;
            // they are left None rather than modeled from the numeric slots.
            x: None,
            y: None,
            w: None,
            h: None,
            parent: parent.map(str::to_string),
            visible: None,
            enabled: None,
        });
        for item in items {
            collect_layout_elements(item, Some(&name), out);
        }
        return;
    }
    for item in items {
        collect_layout_elements(item, parent, out);
    }
}

fn parse_form_layout_internal(
    name: &str,
    object: &str,
    kind: FormKind,
    title: Option<String>,
    layout: &V8Value,
    owner_type_guid: Option<&str>,
    owner_type_label: Option<&str>,
) -> Result<FormLayout, String> {
    let top = layout
        .as_list()
        .ok_or_else(|| format!("form {} layout is not a list", name))?;
    if top.len() < 2 {
        return Err(format!("form {} layout is too short", name));
    }
    let items_list = top[1]
        .as_list()
        .ok_or_else(|| format!("form {} layout [1] is not a list", name))?;
    let mut elements = Vec::with_capacity(items_list.len());
    for item in items_list {
        collect_layout_elements(item, None, &mut elements);
    }
    let mut attributes = Vec::new();
    if let Some(attrs) = top.get(3) {
        collect_form_attributes(attrs, owner_type_guid, owner_type_label, &mut attributes);
    }
    elements.shrink_to_fit();
    attributes.shrink_to_fit();
    // No command/event/module data is present in this infobase's CONFIG files;
    // these stay empty until a configuration with such streams is observed.
    Ok(FormLayout {
        name: name.to_string(),
        object: object.to_string(),
        kind,
        title,
        attributes,
        elements,
        commands: Vec::new(),
        events: Vec::new(),
        module: String::new(),
    })
}

/// Parse a `.0` form layout V8 value without an owner-object type context.
pub fn parse_form_layout(
    name: &str,
    object: &str,
    kind: FormKind,
    title: Option<String>,
    layout: &V8Value,
) -> Result<FormLayout, String> {
    parse_form_layout_internal(name, object, kind, title, layout, None, None)
}

/// Parse all form layouts for the metadata objects in `config`, linking form
/// metadata GUIDs and CONFIG files to the `.0` layout streams.
pub fn load_form_layouts(
    file: &Cd1File,
    config: &Configuration,
) -> Result<Vec<FormLayout>, String> {
    let files = load_config_v8_files(file)?;
    if files.is_empty() {
        return Err("CONFIG table has no metadata files".to_string());
    }
    let mut files_by_name: HashMap<String, &V8Value> = HashMap::new();
    for (name, value) in &files {
        files_by_name.insert(name.to_ascii_lowercase(), value);
    }

    let mut forms_by_guid: HashMap<String, FormFileInfo<'_>> = HashMap::new();
    for (filename, value) in &files {
        if let Some((guid, name, synonym)) = form_metadata_desc(value) {
            let layout = files_by_name
                .get(&format!("{}.0", filename.to_ascii_lowercase()))
                .or_else(|| {
                    files_by_name.get(&format!("{}.0", guid.to_ascii_lowercase()))
                })
                .copied();
            forms_by_guid.insert(
                guid.to_ascii_lowercase(),
                FormFileInfo {
                    name,
                    title: synonym,
                    layout,
                },
            );
        }
    }

    let mut object_infos: Vec<(Option<ObjectKind>, String, Option<String>, Vec<String>)> =
        Vec::new();
    for (_, value) in &files {
        if let Some((kind, object_name, type_guid)) = object_metadata_file(value) {
            let mut form_refs = Vec::new();
            let mut seen = std::collections::HashSet::new();
            collect_form_refs(value, &forms_by_guid, &mut form_refs, &mut seen);
            object_infos.push((kind, object_name, type_guid, form_refs));
        }
    }

    let mut out = Vec::new();
    for object in &config.objects {
        // Match by kind and name first, then by name alone (names are not
        // globally unique across kinds in the accounting configuration).
        let info = object_infos
            .iter()
            .find(|(kind, name, _, _)| *kind == Some(object.kind.clone()) && name == &object.name)
            .or_else(|| object_infos.iter().find(|(_, name, _, _)| name == &object.name));
        let (object_type_guid, form_refs): (Option<&str>, &[String]) = match info {
            Some((_, _, type_guid, refs)) => (type_guid.as_deref(), refs.as_slice()),
            None => (None, &[]),
        };
        let type_label = match object.kind {
            ObjectKind::Catalog => Some("CatalogObject"),
            ObjectKind::Document => Some("DocumentObject"),
            _ => None,
        };
        for form_meta in &object.forms {
            let mut selected: Option<&FormFileInfo<'_>> = None;
            for guid in form_refs {
                if let Some(info) = forms_by_guid.get(guid) {
                    if info.name == form_meta.name {
                        selected = Some(info);
                        break;
                    }
                }
            }
            if selected.is_none() {
                let mut unique: Option<&FormFileInfo<'_>> = None;
                let mut ambiguous = false;
                for info in forms_by_guid.values() {
                    if info.name == form_meta.name {
                        if unique.is_some() {
                            ambiguous = true;
                            break;
                        }
                        unique = Some(info);
                    }
                }
                if !ambiguous {
                    selected = unique;
                }
            }
            // A form without a matching CONFIG metadata stream or without a
            // decodable `.0` layout (text/binary in the accounting base) is
            // skipped; its metadata still stays on the object.
            let Some(info) = selected else {
                continue;
            };
            let Some(layout) = info.layout else {
                continue;
            };
            let parsed = parse_form_layout_internal(
                &form_meta.name,
                &object.name,
                form_meta.kind,
                Some(info.title.clone()),
                layout,
                object_type_guid,
                type_label,
            )?;
            out.push(parsed);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::loader::parse_v8_json;

    fn synthetic_layout() -> V8Value {
        let text = r##"{4,
            {
             {55,{3,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,"Список",0,0,0,{1,0},{1,0},
              {37,{1,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,2,"Код",1,0,{1,0},{1,0},
               {22,{2,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,8,"КодКонтекстноеМеню",{1,0},{1,0}
               }
              }
             },
             {37,{4,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,2,"Наименование",1,0,{1,0},{1,0}}
            },
            "",
            {4,1,
             {9,{1},0,"Объект",{1,0},{"Pattern",{"#",6d01f5a2-074f-4c04-87c2-8289206c3bb6}},
              0,0,0,0,1,1,0,0},
             0,0,{}
            },
            0,0}"##;
        parse_v8_json(text).unwrap()
    }

    #[test]
    fn parses_accounting_tag3_layout() {
        let text = r##"{3,
            {49,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,0,{1,0},
             {22,{2,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,8,"Группа",{1,0},{1,0},
              {34,{3,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,2,"СтрокаПоиска",{1,0},{1,0},
               {11,{4,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,3,"СтрокаПоискаExtendedTooltip",{1,0},{1,0}
              }
             },
             {22,{5,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,8,"Navigator",{1,0},{1,0}}
            }},
            "#Область ОбработчикиСобытия",
            {4,1,
             {9,{1},0,"Список",{1,0},{"Pattern",{"#",65abad24-838b-4987-8b35-ed9e2bd4d9c8}},
               0,0,0,0,1,0,0,0}
            },
            0,0}"##;
        let value = parse_v8_json(text).unwrap();
        let layout = parse_form_layout(
            "ФормаРасширенныйПоиск",
            "РегистрацииВНалоговомОргане",
            FormKind::List,
            Some("Расширенный поиск".into()),
            &value,
        )
        .unwrap();
        let names: Vec<&str> = layout.elements.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Группа", "СтрокаПоиска", "СтрокаПоискаExtendedTooltip", "Navigator"]
        );
        assert_eq!(layout.elements[0].kind, ElementKindInfo::Group);
        assert_eq!(layout.elements[0].parent, None);
        assert_eq!(layout.elements[1].kind, ElementKindInfo::Field);
        assert_eq!(layout.elements[1].parent.as_deref(), Some("Группа"));
        assert_eq!(layout.elements[2].kind, ElementKindInfo::ExtendedTooltip);
        assert_eq!(layout.elements[2].parent.as_deref(), Some("СтрокаПоиска"));
        // Root record (tag 49) carries no name and is not an element.
        assert!(!names.contains(&"0"));
        assert_eq!(layout.attributes.len(), 1);
        assert_eq!(layout.attributes[0].name, "Список");
        assert_eq!(layout.attributes[0].ty_hint.as_deref(), Some("DynamicList"));
        assert!(!layout.attributes[0].main);
    }

    #[test]
    fn parses_accounting_form_metadata_descriptor() {
        let text = r#"{1,{0,{12,{1,{0,0,4dc312a0-e86a-48d1-a381-2a7ae569fa8d},"ФормаСписка",{1,"ru","Форма списка"},"",0,1,00000000-0000-0000-0000-000000000000,3},0,1,{0}}},0}"#;
        let (guid, name, synonym) = form_metadata_desc(&parse_v8_json(text).unwrap()).unwrap();
        assert_eq!(guid, "4dc312a0-e86a-48d1-a381-2a7ae569fa8d");
        assert_eq!(name, "ФормаСписка");
        assert_eq!(synonym, "Форма списка");
    }

    #[test]
    fn parses_synthetic_form_layout_elements_and_attributes() {
        let value = synthetic_layout();
        let layout = parse_form_layout(
            "ФормаЭлемента",
            "Номенклатура",
            FormKind::Item,
            Some("Форма элемента".into()),
            &value,
        )
        .unwrap();
        assert_eq!(layout.name, "ФормаЭлемента");
        assert_eq!(layout.object, "Номенклатура");
        assert_eq!(layout.kind, FormKind::Item);
        assert_eq!(layout.title.as_deref(), Some("Форма элемента"));
        assert!(layout.commands.is_empty());
        assert!(layout.events.is_empty());
        assert!(layout.module.is_empty());

        assert_eq!(layout.attributes.len(), 1);
        assert_eq!(layout.attributes[0].name, "Объект");
        assert_eq!(
            layout.attributes[0].ty_hint.as_deref(),
            Some("#6d01f5a2-074f-4c04-87c2-8289206c3bb6")
        );
        assert!(layout.attributes[0].main);

        let names: Vec<&str> = layout.elements.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["Список", "Код", "КодКонтекстноеМеню", "Наименование"]);
        assert_eq!(layout.elements[0].kind, ElementKindInfo::Table);
        assert_eq!(layout.elements[0].parent, None);
        assert_eq!(layout.elements[1].kind, ElementKindInfo::Field);
        assert_eq!(layout.elements[1].parent.as_deref(), Some("Список"));
        assert_eq!(layout.elements[2].kind, ElementKindInfo::ContextMenu);
        assert_eq!(layout.elements[2].parent.as_deref(), Some("Код"));
        assert_eq!(layout.elements[3].kind, ElementKindInfo::Field);
        assert_eq!(layout.elements[3].parent, None);
        assert!(layout.elements.iter().all(|e| e.x.is_none()
            && e.y.is_none()
            && e.w.is_none()
            && e.h.is_none()
            && e.data_path.is_none()
            && e.title.is_none()
            && e.visible.is_none()
            && e.enabled.is_none()));
    }

    #[test]
    fn resolves_synthetic_attribute_type_context() {
        let value = synthetic_layout();
        let layout = parse_form_layout_internal(
            "ФормаЭлемента",
            "Номенклатура",
            FormKind::Item,
            Some("Форма элемента".into()),
            &value,
            Some("6d01f5a2-074f-4c04-87c2-8289206c3bb6"),
            Some("CatalogObject"),
        )
        .unwrap();
        assert_eq!(
            layout.attributes[0].ty_hint.as_deref(),
            Some("CatalogObject")
        );

        let list_attr = r##"{9,{1},0,"Список",{1,0},{"Pattern",{"#",65abad24-838b-4987-8b35-ed9e2bd4d9c8}},{0,0},{0,0},{0,0},{0,0},1,0}"##;
        let mut attrs = Vec::new();
        collect_form_attributes(&parse_v8_json(list_attr).unwrap(), None, None, &mut attrs);
        assert_eq!(attrs[0].name, "Список");
        assert_eq!(attrs[0].ty_hint.as_deref(), Some("DynamicList"));
        assert!(!attrs[0].main);
    }

    #[test]
    fn parses_synthetic_form_metadata_descriptor() {
        let text = r#"{1,{0,{13,{3,{1,0,4dc312a0-e86a-48d1-a381-2a7ae569fa8d},"ФормаСписка",{1,"ru","Форма списка"},"",0,0,00000000-0000-0000-0000-000000000000,0},0,1,{0}}},0}"#;
        let value = parse_v8_json(text).unwrap();
        let (guid, name, synonym) = form_metadata_desc(&value).unwrap();
        assert_eq!(guid, "4dc312a0-e86a-48d1-a381-2a7ae569fa8d");
        assert_eq!(name, "ФормаСписка");
        assert_eq!(synonym, "Форма списка");
    }

    #[test]
    fn parses_nested_and_direct_form_metadata_descriptors() {
        let guid = "4dc312a0-e86a-48d1-a381-2a7ae569fa8d";
        let nested12 = r##"{1,{1,{0,{12,{1,{0,0,FORM_GUID},"ФормаОтчета",{1,"ru","Форма отчета"},"",0,1,32e087ab-1491-49b6-aba7-43571b41ac2b,3},0,1,{2,{"#",1708fdaa-cbce-4289-b373-07a5a74bee91,1}}},{0}}},0}"##.replace("FORM_GUID", guid);
        let nested14 = r##"{1,{1,{0,{14,{3,{1,0,FORM_GUID},"ФормаОтчета",{1,"ru","Форма отчета"},"",0,0,00000000-0000-0000-0000-000000000000,0},0,1,{2,{"#",1708fdaa-cbce-4289-b373-07a5a74bee91,1}},0},{0}}},0}"##.replace("FORM_GUID", guid);
        let direct13 = r##"{1,{13,{3,{1,0,FORM_GUID},"ФормаВыбора",{1,"ru","Форма выбора"},"",0,0,00000000-0000-0000-0000-000000000000,0},0,1,{2,{"#",1708fdaa-cbce-4289-b373-07a5a74bee91,1}}},0}"##.replace("FORM_GUID", guid);
        for (text, name) in [
            (nested12.as_str(), "ФормаОтчета"),
            (nested14.as_str(), "ФормаОтчета"),
            (direct13.as_str(), "ФормаВыбора"),
        ] {
            let value = parse_v8_json(text).unwrap();
            let (g, n, _) = form_metadata_desc(&value).expect("form descriptor");
            assert_eq!(g, guid);
            assert_eq!(n, name);
            assert!(object_metadata_file(&value).is_none());
        }
        let old = parse_v8_json(r#"{1,{0,{13,{3,{1,0,4dc312a0-e86a-48d1-a381-2a7ae569fa8d},"ФормаСписка",{1,"ru","Форма списка"},"",0,0,00000000-0000-0000-0000-000000000000,0},0,1,{0}}},0}"#).unwrap();
        assert!(form_metadata_desc(&old).is_some());
        assert!(object_metadata_file(&old).is_none());
        // An event handler wrapper with inner tag 0 is not a form.
        let handler = r#"{1,{1,{0,{0,0,FORM_GUID},"Обработчик",{1,"ru","Обработчик"},"",{"Pattern",{"B"}},"BeforeWrite",00000000-0000-0000-0000-000000000000,"ОбработчикПередЗаписью",0}}}"#.replace("FORM_GUID", guid);
        let handler = parse_v8_json(&handler).unwrap();
        assert!(form_metadata_desc(&handler).is_none());
        assert!(object_metadata_file(&handler).is_none());
    }

    #[test]
    fn loads_real_form_layouts_when_available() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();
        let config = crate::meta::loader::load_configuration(&file).unwrap();
        let layouts = load_form_layouts(&file, &config).unwrap();
        assert_eq!(layouts.len(), 4);
        let cat_item = layouts
            .iter()
            .find(|l| l.name == "ФормаЭлемента" && l.object == "Номенклатура")
            .unwrap();
        assert_eq!(cat_item.kind, FormKind::Item);
        assert_eq!(cat_item.title.as_deref(), Some("Форма элемента"));
        assert_eq!(cat_item.attributes.len(), 1);
        assert_eq!(cat_item.attributes[0].name, "Объект");
        assert_eq!(cat_item.attributes[0].ty_hint.as_deref(), Some("CatalogObject"));
        assert!(cat_item.attributes[0].main);
        let cat_fields: Vec<&str> = cat_item
            .elements
            .iter()
            .filter(|e| e.kind == ElementKindInfo::Field && e.parent.is_none())
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(cat_fields, vec!["Код", "Наименование"]);

        let cat_list = layouts
            .iter()
            .find(|l| l.name == "ФормаСписка" && l.object == "Номенклатура")
            .unwrap();
        assert_eq!(cat_list.kind, FormKind::List);
        assert_eq!(cat_list.attributes[0].name, "Список");
        assert_eq!(cat_list.attributes[0].ty_hint.as_deref(), Some("DynamicList"));
        assert!(!cat_list.attributes[0].main);
        let table = cat_list
            .elements
            .iter()
            .find(|e| e.kind == ElementKindInfo::Table)
            .unwrap();
        assert_eq!(table.name, "Список");
        let columns: Vec<&str> = cat_list
            .elements
            .iter()
            .filter(|e| e.kind == ElementKindInfo::Field && e.parent.as_deref() == Some("Список"))
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(columns, vec!["Наименование", "Код"]);

        let doc_item = layouts
            .iter()
            .find(|l| l.name == "ФормаДокумента" && l.object == "Заказы")
            .unwrap();
        assert_eq!(doc_item.attributes[0].name, "Объект");
        assert_eq!(doc_item.attributes[0].ty_hint.as_deref(), Some("DocumentObject"));
        let tovary = doc_item
            .elements
            .iter()
            .find(|e| e.name == "Товары")
            .unwrap();
        assert_eq!(tovary.kind, ElementKindInfo::Table);
        let ts_columns: Vec<&str> = doc_item
            .elements
            .iter()
            .filter(|e| e.kind == ElementKindInfo::Field && e.parent.as_deref() == Some("Товары"))
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(
            ts_columns,
            vec![
                "ТоварыНомерСтроки",
                "ТоварыНоменклатура",
                "ТоварыЦена",
                "ТоварыКоличество",
                "ТоварыСкидка",
                "ТоварыСумма"
            ]
        );
        assert!(layouts
            .iter()
            .all(|l| l.commands.is_empty() && l.events.is_empty() && l.module.is_empty()));
    }
}
