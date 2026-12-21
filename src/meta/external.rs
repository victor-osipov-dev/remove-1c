//! External data sources and COM connections (1C "Внешние источники данных",
//! "COM-соединение").
//!
//! An [`ExternalDataSource`] describes an outside database reached through a
//! provider (COM connector, ODBC, HTTP). It exposes [`ExternalTable`]s with
//! typed [`ExternalField`]s. The configuration stores only the connection
//! description: credentials must come from the environment and never be
//! written into project files.
//!
//! Row data of external tables lives in `query::external` (it is queried
//! through the composition pipeline).

use super::TypeDef;
use std::fmt;

/// How an external source is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalConnectionKind {
    /// COM connector (`V83.COMConnector`).
    ComConnector,
    /// ODBC driver.
    Odbc,
    /// HTTP service.
    Http,
}

impl ExternalConnectionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ExternalConnectionKind::ComConnector => "COM",
            ExternalConnectionKind::Odbc => "ODBC",
            ExternalConnectionKind::Http => "HTTP",
        }
    }
}

impl fmt::Display for ExternalConnectionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Field of an external table.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalField {
    pub name: String,
    pub ty: TypeDef,
    pub nullable: bool,
}

impl ExternalField {
    pub fn new(name: impl Into<String>, ty: TypeDef) -> Self {
        Self {
            name: name.into(),
            ty,
            nullable: true,
        }
    }

    pub fn required(mut self) -> Self {
        self.nullable = false;
        self
    }
}

/// Table exposed by an external source.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalTable {
    pub name: String,
    pub fields: Vec<ExternalField>,
}

impl ExternalTable {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            fields: Vec::new(),
        }
    }

    pub fn with_field(mut self, field: ExternalField) -> Self {
        self.fields.push(field);
        self
    }

    pub fn field(&self, name: &str) -> Option<&ExternalField> {
        self.fields.iter().find(|f| names_eq(&f.name, name))
    }

    pub fn column_names(&self) -> Vec<String> {
        self.fields.iter().map(|f| f.name.clone()).collect()
    }
}

/// One external data source.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalDataSource {
    pub name: String,
    pub kind: ExternalConnectionKind,
    /// Opaque provider-specific connection description (no secrets).
    pub connection: String,
    pub tables: Vec<ExternalTable>,
}

impl ExternalDataSource {
    pub fn new(
        name: impl Into<String>,
        kind: ExternalConnectionKind,
        connection: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            kind,
            connection: connection.into(),
            tables: Vec::new(),
        }
    }

    pub fn with_table(mut self, table: ExternalTable) -> Self {
        self.tables.push(table);
        self
    }

    pub fn table(&self, name: &str) -> Option<&ExternalTable> {
        self.tables.iter().find(|t| names_eq(&t.name, name))
    }

    pub fn remove_table(&mut self, name: &str) -> Option<ExternalTable> {
        let index = self.tables.iter().position(|t| names_eq(&t.name, name))?;
        Some(self.tables.remove(index))
    }

    /// Checks names and uniqueness inside the source.
    pub fn validate(&self) -> Result<(), ExternalError> {
        if self.name.trim().is_empty() {
            return Err(ExternalError::EmptyName("external source"));
        }
        let mut tables = Vec::new();
        for table in &self.tables {
            if table.name.trim().is_empty() {
                return Err(ExternalError::EmptyName("external table"));
            }
            if tables.iter().any(|name: &String| names_eq(name, &table.name)) {
                return Err(ExternalError::DuplicateTable {
                    source: self.name.clone(),
                    table: table.name.clone(),
                });
            }
            tables.push(table.name.clone());

            let mut fields = Vec::new();
            for field in &table.fields {
                if field.name.trim().is_empty() {
                    return Err(ExternalError::EmptyName("external field"));
                }
                if fields.iter().any(|name: &String| names_eq(name, &field.name)) {
                    return Err(ExternalError::DuplicateField {
                        table: table.name.clone(),
                        field: field.name.clone(),
                    });
                }
                fields.push(field.name.clone());
            }
        }
        Ok(())
    }
}

/// Registry of external sources of an infobase.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExternalSources {
    sources: Vec<ExternalDataSource>,
}

impl ExternalSources {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a source after validating it; names are unique case-insensitively.
    pub fn add_source(&mut self, source: ExternalDataSource) -> Result<(), ExternalError> {
        source.validate()?;
        if self.source(&source.name).is_some() {
            return Err(ExternalError::DuplicateSource(source.name));
        }
        self.sources.push(source);
        Ok(())
    }

    pub fn remove_source(&mut self, name: &str) -> Option<ExternalDataSource> {
        let index = self.sources.iter().position(|s| names_eq(&s.name, name))?;
        Some(self.sources.remove(index))
    }

    pub fn source(&self, name: &str) -> Option<&ExternalDataSource> {
        self.sources.iter().find(|s| names_eq(&s.name, name))
    }

    pub fn source_mut(&mut self, name: &str) -> Option<&mut ExternalDataSource> {
        self.sources.iter_mut().find(|s| names_eq(&s.name, name))
    }

    pub fn table(&self, source: &str, table: &str) -> Option<&ExternalTable> {
        self.source(source)?.table(table)
    }

    pub fn names(&self) -> Vec<&str> {
        self.sources.iter().map(|s| s.name.as_str()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }
}

/// Validation error of an external source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalError {
    EmptyName(&'static str),
    DuplicateSource(String),
    DuplicateTable { source: String, table: String },
    DuplicateField { table: String, field: String },
}

impl fmt::Display for ExternalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExternalError::EmptyName(kind) => write!(f, "{} name must not be empty", kind),
            ExternalError::DuplicateSource(name) => {
                write!(f, "duplicate external source '{}'", name)
            }
            ExternalError::DuplicateTable { source, table } => {
                write!(f, "duplicate table '{}' in source '{}'", table, source)
            }
            ExternalError::DuplicateField { table, field } => {
                write!(f, "duplicate field '{}' in table '{}'", field, table)
            }
        }
    }
}

impl std::error::Error for ExternalError {}

fn names_eq(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> ExternalDataSource {
        ExternalDataSource::new("ВнешняяБаза", ExternalConnectionKind::ComConnector, "File=ext.1CD")
            .with_table(
                ExternalTable::new("Контрагенты")
                    .with_field(ExternalField::new("Код", TypeDef::String { length: 9 }).required())
                    .with_field(ExternalField::new("Наименование", TypeDef::String { length: 100 })),
            )
    }

    #[test]
    fn registry_adds_finds_and_removes_sources() {
        let mut sources = ExternalSources::new();
        assert!(sources.is_empty());
        sources.add_source(source()).unwrap();
        assert_eq!(sources.names(), vec!["ВнешняяБаза"]);
        assert_eq!(
            sources.table("внешняябаза", "контрагенты").unwrap().fields.len(),
            2
        );
        assert_eq!(
            sources
                .source("ВнешняяБаза")
                .unwrap()
                .table("Контрагенты")
                .unwrap()
                .field("код")
                .unwrap()
                .nullable,
            false
        );
        assert_eq!(source().kind.to_string(), "COM");

        sources
            .source_mut("ВнешняяБаза")
            .unwrap()
            .remove_table("Контрагенты")
            .unwrap();
        assert!(sources.table("ВнешняяБаза", "Контрагенты").is_none());
        assert!(sources.remove_source("ВнешняяБаза").is_some());
        assert!(sources.remove_source("ВнешняяБаза").is_none());
    }

    #[test]
    fn validation_rejects_empty_and_duplicate_names() {
        let mut sources = ExternalSources::new();
        let empty = ExternalDataSource::new("  ", ExternalConnectionKind::Odbc, "");
        assert_eq!(
            sources.add_source(empty),
            Err(ExternalError::EmptyName("external source"))
        );

        sources.add_source(source()).unwrap();
        let mut duplicate = source();
        duplicate.name = "внешняябаза".into();
        assert_eq!(
            sources.add_source(duplicate),
            Err(ExternalError::DuplicateSource("внешняябаза".into()))
        );

        let mut bad = source();
        bad.tables.push(ExternalTable::new("контрагенты"));
        assert_eq!(
            bad.validate(),
            Err(ExternalError::DuplicateTable {
                source: "ВнешняяБаза".into(),
                table: "контрагенты".into()
            })
        );

        let mut bad = ExternalTable::new("Т");
        bad.fields.push(ExternalField::new("Поле", TypeDef::Any));
        bad.fields.push(ExternalField::new("поле", TypeDef::Any));
        let bad = ExternalDataSource::new("S", ExternalConnectionKind::Http, "").with_table(bad);
        assert_eq!(
            bad.validate(),
            Err(ExternalError::DuplicateField {
                table: "Т".into(),
                field: "поле".into()
            })
        );
    }
}
