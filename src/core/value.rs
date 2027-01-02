//! Runtime values of the 1C data model.

use std::collections::BTreeMap;
use std::fmt;

/// Reference to a catalog item / document / other metadata object instance.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ref {
    /// Metadata object name, e.g. "Номенклатура" or "Заказы".
    pub object: String,
    /// Item key: code for catalogs, number for documents.
    pub key: String,
}

impl Ref {
    pub fn new(object: &str, key: &str) -> Self {
        Ref {
            object: object.to_string(),
            key: key.to_string(),
        }
    }
}

impl fmt::Display for Ref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.object, self.key)
    }
}

/// Truncates a `Value::Date` to its calendar day (`00:00:00`), as performed by
/// typed attribute assignment for date-only attributes.
pub fn truncate_date_to_day(value: Value) -> Value {
    match value {
        Value::Date(s) => {
            let t = s.trim();
            if t.is_empty() {
                return Value::Date(s);
            }
            let day = t.split([' ', 'T']).next().unwrap_or(t);
            if day.len() >= 10 && day.as_bytes().get(4) == Some(&b'-') {
                Value::Date(format!("{}T00:00:00", day))
            } else {
                Value::Date(format!("{} 00:00:00", day))
            }
        }
        other => other,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    /// Date/time in 1C display form `DD.MM.YYYY H:MM:SS` (empty = empty date).
    Date(String),
    Ref(Ref),
    Array(Vec<Value>),
    Structure(BTreeMap<String, Value>),
    /// 1C `Соответствие` / `Map`: insertion-ordered key/value pairs.
    Map(Vec<(Value, Value)>),
    /// Opaque interpreter handle for a `Запрос` query object.
    Query(usize),
    /// Opaque interpreter handle for a query result.
    QueryResult(usize),
    /// Opaque interpreter handle for a query selection cursor.
    QuerySelection(usize),
    /// Global `Справочники` / `Catalogs` collection root.
    CatalogsRoot,
    /// Global `Документы` / `Documents` collection root.
    DocumentsRoot,
    /// Specific catalog metadata collection (`Справочники.Номенклатура`).
    CatalogManager(String),
    /// Specific document metadata collection (`Документы.Заказы`).
    DocumentManager(String),
    /// Opaque interpreter handle for a catalog item object.
    CatalogObject(usize),
    /// Opaque interpreter handle for a document object.
    DocumentObject(usize),
    /// Opaque interpreter handle for a document tabular section.
    TabularSection(usize),
    /// Opaque interpreter handle for a tabular section row.
    TabularRow(usize),
    /// Opaque interpreter handle for a `ТаблицаЗначений` value table.
    ValueTable(usize),
    /// Opaque interpreter handle for a value table column collection.
    ValueTableColumns(usize),
    /// Opaque interpreter handle for a value table row.
    ValueTableRow(usize),
}

impl Default for Value {
    fn default() -> Self {
        Value::Undefined
    }
}

impl Value {
    pub fn is_filled(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => *n != 0.0,
            Value::String(s) => !s.is_empty(),
            Value::Date(s) => {
                let t = s.trim();
                !(t.is_empty()
                    || t == "01.01.0001"
                    || t.starts_with("01.01.0001 ")
                    || t == "0001-01-01"
                    || t.starts_with("0001-01-01T"))
            }
            Value::Ref(r) => !r.key.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Structure(s) => s.keys().any(|k| k.as_str() != "\u{1}1c_shared_id"),
            Value::Map(m) => !m.is_empty(),
            Value::Query(_)
            | Value::QueryResult(_)
            | Value::QuerySelection(_)
            | Value::CatalogsRoot
            | Value::DocumentsRoot
            | Value::CatalogManager(_)
            | Value::DocumentManager(_)
            | Value::CatalogObject(_)
            | Value::DocumentObject(_)
            | Value::TabularSection(_)
            | Value::TabularRow(_)
            | Value::ValueTable(_)
            | Value::ValueTableColumns(_)
            | Value::ValueTableRow(_) => true,
        }
    }

    pub fn as_number(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// 1C-style string conversion (`Строка()`), also used for display.
    pub fn to_1c_string(&self) -> String {
        match self {
            Value::Undefined => String::new(),
            Value::Null => String::new(),
            Value::Bool(b) => if *b { "Да" } else { "Нет" }.to_string(),
            Value::Number(n) => format_number(*n),
            Value::String(s) => s.clone(),
            Value::Date(s) => s.clone(),
            Value::Ref(r) => r.key.clone(),
            Value::Array(_) => String::new(),
            Value::Structure(st) => {
                if let Some(Value::String(kind)) = st.get("\u{1}1c_kind") {
                    let k = kind.to_lowercase();
                    if k == "элементотборанабора" || k == "элементотбора" {
                        if let Some(v) = st.get("Значение") {
                            return v.to_1c_string();
                        }
                    }
                    if k == "тип" {
                        if let Some(v) = st.get("Имя") {
                            return v.to_1c_string();
                        }
                    }
                    if k == "двоичныеданные" || k == "binarydata" {
                        if let Some(Value::String(s)) = st.get("Данные") {
                            return s.clone();
                        }
                    }
                    if k == "уникальныйидентификатор" || k == "uuid" {
                        if let Some(Value::String(s)) = st.get("Строка") {
                            return s.clone();
                        }
                    }
                }
                String::new()
            }
            Value::Map(_) => String::new(),
            Value::Query(_) => "Запрос".to_string(),
            Value::QueryResult(_) => "РезультатЗапроса".to_string(),
            Value::QuerySelection(_) => "ВыборкаИзРезультатаЗапроса".to_string(),
            Value::CatalogsRoot => "Справочники".to_string(),
            Value::DocumentsRoot => "Документы".to_string(),
            Value::CatalogManager(name) | Value::DocumentManager(name) => name.clone(),
            Value::CatalogObject(_) => "ЭлементСправочника".to_string(),
            Value::DocumentObject(_) => "ДокументОбъект".to_string(),
            Value::TabularSection(_) => "ТабличнаяЧасть".to_string(),
            Value::TabularRow(_) => "СтрокаТабличнойЧасти".to_string(),
            Value::ValueTable(_) => "ТаблицаЗначений".to_string(),
            Value::ValueTableColumns(_) => "КолонкиТаблицыЗначений".to_string(),
            Value::ValueTableRow(_) => "СтрокаТаблицыЗначений".to_string(),
        }
    }

    /// Truthiness for conditions (`Если Значение Тогда`).
    pub fn truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => *n != 0.0,
            Value::String(s) => !s.is_empty(),
            Value::Date(s) => !s.is_empty(),
            Value::Ref(_) => true,
            Value::Array(a) => !a.is_empty(),
            Value::Structure(s) => s.keys().any(|k| k.as_str() != "\u{1}1c_shared_id"),
            Value::Map(m) => !m.is_empty(),
            Value::Query(_)
            | Value::QueryResult(_)
            | Value::QuerySelection(_)
            | Value::CatalogsRoot
            | Value::DocumentsRoot
            | Value::CatalogManager(_)
            | Value::DocumentManager(_)
            | Value::CatalogObject(_)
            | Value::DocumentObject(_)
            | Value::TabularSection(_)
            | Value::TabularRow(_)
            | Value::ValueTable(_)
            | Value::ValueTableColumns(_)
            | Value::ValueTableRow(_) => true,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Undefined => write!(f, "Неопределено"),
            Value::Null => write!(f, "NULL"),
            Value::Bool(b) => write!(f, "{}", if *b { "Да" } else { "Нет" }),
            Value::Number(n) => write!(f, "{}", format_number(*n)),
            Value::String(s) => write!(f, "{}", s),
            Value::Date(s) => write!(f, "{}", s),
            Value::Ref(r) => write!(f, "{}", r),
            Value::Array(_) => write!(f, "Массив"),
            Value::Structure(_) => write!(f, "Структура"),
            Value::Map(_) => write!(f, "Соответствие"),
            Value::Query(_) => write!(f, "Запрос"),
            Value::QueryResult(_) => write!(f, "РезультатЗапроса"),
            Value::QuerySelection(_) => write!(f, "ВыборкаИзРезультатаЗапроса"),
            Value::CatalogsRoot => write!(f, "Справочники"),
            Value::DocumentsRoot => write!(f, "Документы"),
            Value::CatalogManager(name) | Value::DocumentManager(name) => write!(f, "{}", name),
            Value::CatalogObject(_) => write!(f, "ЭлементСправочника"),
            Value::DocumentObject(_) => write!(f, "ДокументОбъект"),
            Value::TabularSection(_) => write!(f, "ТабличнаяЧасть"),
            Value::TabularRow(_) => write!(f, "СтрокаТабличнойЧасти"),
            Value::ValueTable(_) => write!(f, "ТаблицаЗначений"),
            Value::ValueTableColumns(_) => write!(f, "КолонкиТаблицыЗначений"),
            Value::ValueTableRow(_) => write!(f, "СтрокаТаблицыЗначений"),
        }
    }
}

impl Value {
    /// Releases over-allocated heap capacity held by this value (strings,
    /// arrays, structures, maps and references) without changing its contents
    /// or equality. Returns the number of bytes released (estimate for nested
    /// containers; zero when nothing had spare capacity).
    pub fn shrink_to_fit(&mut self) -> u64 {
        match self {
            Value::String(s) | Value::Date(s) => shrink_string(s),
            Value::Ref(r) => shrink_string(&mut r.object) + shrink_string(&mut r.key),
            Value::CatalogManager(name) | Value::DocumentManager(name) => shrink_string(name),
            Value::Array(items) => {
                let mut freed = shrink_vec(items);
                for item in items {
                    freed += item.shrink_to_fit();
                }
                freed
            }
            Value::Structure(map) => {
                let mut freed = 0;
                for value in map.values_mut() {
                    freed += value.shrink_to_fit();
                }
                freed
            }
            Value::Map(pairs) => {
                let mut freed = shrink_vec(pairs);
                for (key, value) in pairs {
                    freed += key.shrink_to_fit();
                    freed += value.shrink_to_fit();
                }
                freed
            }
            Value::Undefined
            | Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::Query(_)
            | Value::QueryResult(_)
            | Value::QuerySelection(_)
            | Value::CatalogsRoot
            | Value::DocumentsRoot
            | Value::CatalogObject(_)
            | Value::DocumentObject(_)
            | Value::TabularSection(_)
            | Value::TabularRow(_)
            | Value::ValueTable(_)
            | Value::ValueTableColumns(_)
            | Value::ValueTableRow(_) => 0,
        }
    }
}

/// Bytes of spare capacity inside a string before shrinking it in place.
pub(crate) fn shrink_string(s: &mut String) -> u64 {
    let cap = s.capacity();
    let len = s.len();
    if cap > len {
        s.shrink_to_fit();
        (cap - s.capacity()).max(0) as u64
    } else {
        0
    }
}

/// Estimated bytes released by shrinking a `Vec` to its length.
pub(crate) fn shrink_vec<T>(vec: &mut Vec<T>) -> u64 {
    let cap = vec.capacity();
    let len = vec.len();
    if cap > len {
        vec.shrink_to_fit();
        (cap.saturating_sub(vec.capacity()) * std::mem::size_of::<T>()) as u64
    } else {
        0
    }
}

/// Formats a number without trailing zeros using comma as decimal separator:
/// `100` -> "100", `10.5` -> "10,5", `100.0` -> "100".
pub fn format_number(v: f64) -> String {
    if v.is_nan() || v.is_infinite() {
        return String::new();
    }
    let s = format!("{:.10}", v);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_numbers_like_1c() {
        assert_eq!(format_number(100.0), "100");
        assert_eq!(format_number(10.5), "10,5");
        assert_eq!(format_number(0.0), "0");
        assert_eq!(format_number(-2.25), "-2,25");
    }

    #[test]
    fn truthiness() {
        assert!(!Value::Undefined.truthy());
        assert!(Value::Number(1.0).truthy());
        assert!(!Value::String(String::new()).truthy());
        assert!(Value::Bool(true).truthy());
    }

    #[test]
    fn empty_dates_and_date_only_truncation() {
        assert!(!Value::Date("01.01.0001 00:00:00".into()).is_filled());
        assert!(!Value::Date("0001-01-01T00:00:00".into()).is_filled());
        assert!(Value::Date("31.07.2017 00:00:00".into()).is_filled());
        assert!(Value::Date("2017-07-31T00:00:00".into()).is_filled());
        assert_eq!(
            truncate_date_to_day(Value::Date("31.07.2017 23:59:59".into())),
            Value::Date("31.07.2017 00:00:00".into())
        );
        assert_eq!(
            truncate_date_to_day(Value::Date("2017-07-31T23:59:59".into())),
            Value::Date("2017-07-31T00:00:00".into())
        );
        assert_eq!(
            truncate_date_to_day(Value::Date(String::new())),
            Value::Date(String::new())
        );
        assert_eq!(truncate_date_to_day(Value::Undefined), Value::Undefined);
    }

    fn over_allocated(text: &str, extra: usize) -> String {
        let mut s = String::with_capacity(text.len() + extra);
        s.push_str(text);
        s
    }

    #[test]
    fn shrink_to_fit_releases_spare_capacity_without_changing_values() {
        let mut items = Vec::with_capacity(4);
        items.push(Value::String(over_allocated("alpha", 40)));
        let mut structure = BTreeMap::new();
        structure.insert(
            "Поле".to_string(),
            Value::Ref(Ref {
                object: over_allocated("Справочник", 30),
                key: over_allocated("0001", 30),
            }),
        );
        items.push(Value::Structure(structure));
        let mut pairs = Vec::with_capacity(4);
        pairs.push((
            Value::String(over_allocated("ключ", 20)),
            Value::Date(over_allocated("01.01.2026", 20)),
        ));
        pairs.push((Value::String("x".to_string()), Value::Array(items)));
        let mut value = Value::Map(pairs);
        let expected = value.clone();

        let freed = value.shrink_to_fit();
        assert!(freed > 0, "spare string/vec capacity was not reported");
        assert_eq!(value, expected);
        let Value::Map(pairs) = &value else {
            unreachable!()
        };
        assert_eq!(pairs.capacity(), pairs.len());
        let Value::String(key) = &pairs[0].0 else {
            unreachable!()
        };
        assert_eq!(key.capacity(), key.len());
        let Value::Date(date) = &pairs[0].1 else {
            unreachable!()
        };
        assert_eq!(date.capacity(), date.len());
        let Value::Array(items) = &pairs[1].1 else {
            unreachable!()
        };
        assert_eq!(items.capacity(), items.len());
        let Value::String(text) = &items[0] else {
            unreachable!()
        };
        assert_eq!(text.capacity(), text.len());
        let Value::Structure(structure) = &items[1] else {
            unreachable!()
        };
        let Value::Ref(reference) = structure.get("Поле").unwrap() else {
            unreachable!()
        };
        assert_eq!(reference.object.capacity(), reference.object.len());
        assert_eq!(reference.key.capacity(), reference.key.len());

        assert_eq!(Value::Number(1.0).shrink_to_fit(), 0);
        assert_eq!(Value::Undefined.shrink_to_fit(), 0);
    }
}
