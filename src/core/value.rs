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
            Value::Date(s) => !s.is_empty(),
            Value::Ref(r) => !r.key.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Structure(s) => !s.is_empty(),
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
            Value::Structure(_) => String::new(),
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
            Value::Structure(s) => !s.is_empty(),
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
}
