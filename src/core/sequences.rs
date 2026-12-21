//! Sequences (1C "последовательности"): per-dimension document ordering used
//! to restore a boundary ("последний документ на момент периода") and to keep
//! register totals consistent.
//!
//! A [`Sequence`] stores registered documents (registrar reference, date and
//! dimension values such as warehouse or organization). The boundary for a
//! period and dimension set is the latest registered document with
//! `date <= period` and matching dimension values. [`SequenceManager`] keeps
//! the sequences of an infobase by name.

use crate::core::{Ref, Value};
use std::collections::BTreeMap;

/// One registered document of a sequence.
#[derive(Debug, Clone, PartialEq)]
pub struct SequenceEntry {
    /// Registrar reference ("Заказы.00000001").
    pub registrar: Ref,
    /// Document date, lexically comparable (`ГГГГММДДЧЧММСС` or ISO text).
    pub date: String,
    /// Dimension values (empty for a one-dimensional sequence).
    pub dimensions: BTreeMap<String, Value>,
}

impl SequenceEntry {
    pub fn new(registrar: Ref, date: impl Into<String>) -> Self {
        Self {
            registrar,
            date: date.into(),
            dimensions: BTreeMap::new(),
        }
    }

    pub fn with_dimension(mut self, name: impl Into<String>, value: Value) -> Self {
        self.dimensions.insert(name.into(), value);
        self
    }

    fn matches(&self, dimensions: &BTreeMap<String, Value>) -> bool {
        dimensions
            .iter()
            .all(|(name, value)| self.dimensions.get(name) == Some(value))
    }
}

/// A named sequence with its registered documents in registration order.
#[derive(Debug, Clone, PartialEq)]
pub struct Sequence {
    name: String,
    entries: Vec<SequenceEntry>,
}

impl Sequence {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            entries: Vec::new(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn entries(&self) -> &[SequenceEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Registers (or re-registers) a document: an existing entry with the same
    /// registrar is moved to the end with the new data.
    pub fn register(&mut self, entry: SequenceEntry) {
        self.entries.retain(|e| e.registrar != entry.registrar);
        self.entries.push(entry);
    }

    /// Removes the document; `true` when it was registered.
    pub fn unregister(&mut self, registrar: &Ref) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| &e.registrar != registrar);
        self.entries.len() != before
    }

    /// Last registered document before (or at) `period` for `dimensions`
    /// (`BTreeMap::new()` for the whole sequence).
    pub fn boundary(
        &self,
        period: &str,
        dimensions: &BTreeMap<String, Value>,
    ) -> Option<&SequenceEntry> {
        self.entries
            .iter()
            .filter(|e| e.date.as_str() <= period && e.matches(dimensions))
            .max_by(|a, b| a.date.cmp(&b.date))
    }

    /// Boundary across all dimensions.
    pub fn boundary_all(&self, period: &str) -> Option<&SequenceEntry> {
        self.boundary(period, &BTreeMap::new())
    }

    /// Position (1-based) of a registrar in the sequence, if registered.
    pub fn position(&self, registrar: &Ref) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| &e.registrar == registrar)
            .map(|index| index + 1)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Sequences of an infobase by name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SequenceManager {
    sequences: BTreeMap<String, Sequence>,
}

impl SequenceManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sequence(&self, name: &str) -> Option<&Sequence> {
        self.sequences.get(name)
    }

    pub fn sequence_mut(&mut self, name: &str) -> Option<&mut Sequence> {
        self.sequences.get_mut(name)
    }

    /// Returns the sequence `name`, creating it when missing.
    pub fn get_or_create(&mut self, name: &str) -> &mut Sequence {
        self.sequences
            .entry(name.to_string())
            .or_insert_with(|| Sequence::new(name))
    }

    pub fn names(&self) -> Vec<&str> {
        self.sequences.keys().map(|s| s.as_str()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.sequences.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dims(pairs: &[(&str, &str)]) -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
            .collect()
    }

    fn entry(number: &str, date: &str, warehouse: &str) -> SequenceEntry {
        SequenceEntry::new(Ref::new("Заказы", number), date)
            .with_dimension("Склад", Value::String(warehouse.into()))
    }

    #[test]
    fn register_unregister_and_position() {
        let mut sequence = Sequence::new("Нумерация заказов");
        let first = entry("00000001", "20260101", "Основной");
        let second = entry("00000002", "20260102", "Основной");
        sequence.register(first.clone());
        sequence.register(second.clone());
        assert_eq!(sequence.len(), 2);
        assert_eq!(sequence.position(&first.registrar), Some(1));

        // Re-registering moves the document to the end.
        sequence.register(entry("00000001", "20260103", "Основной"));
        assert_eq!(sequence.position(&first.registrar), Some(2));

        assert!(sequence.unregister(&second.registrar));
        assert!(!sequence.unregister(&second.registrar));
        assert_eq!(sequence.len(), 1);
    }

    #[test]
    fn boundary_by_period_and_dimension() {
        let mut sequence = Sequence::new("Нумерация");
        sequence.register(entry("1", "20260101", "Основной"));
        sequence.register(entry("2", "20260102", "Розница"));
        sequence.register(entry("3", "20260103", "Основной"));
        sequence.register(entry("4", "20260105", "Основной"));

        assert_eq!(
            sequence
                .boundary("20260103", &dims(&[("Склад", "Основной")]))
                .map(|e| e.registrar.key.as_str()),
            Some("3")
        );
        assert_eq!(
            sequence
                .boundary("20260104", &dims(&[("Склад", "Основной")]))
                .map(|e| e.registrar.key.as_str()),
            Some("3")
        );
        assert_eq!(
            sequence
                .boundary("20260105", &dims(&[("Склад", "Розница")]))
                .map(|e| e.registrar.key.as_str()),
            Some("2")
        );
        // Unknown dimension value has no boundary.
        assert!(sequence
            .boundary("20260105", &dims(&[("Склад", "Нет")]))
            .is_none());
        // Period before every document.
        assert!(sequence.boundary_all("20251231").is_none());
        assert_eq!(
            sequence.boundary_all("20260105").map(|e| e.registrar.key.as_str()),
            Some("4")
        );
    }

    #[test]
    fn manager_creates_and_finds_sequences() {
        let mut manager = SequenceManager::new();
        assert!(manager.is_empty());
        manager.get_or_create("Заказы").register(entry("1", "20260101", "Основной"));
        manager.get_or_create("Заказы").register(entry("2", "20260102", "Основной"));
        manager.get_or_create("Партии");

        assert_eq!(manager.names(), vec!["Заказы", "Партии"]);
        assert_eq!(manager.sequence("Заказы").unwrap().len(), 2);
        assert_eq!(
            manager.sequence("Заказы").unwrap().boundary_all("20260102").unwrap().registrar.key,
            "2"
        );
        assert!(manager.sequence("Партии").unwrap().is_empty());
        assert!(manager.sequence("Нет").is_none());

        manager.sequence_mut("Заказы").unwrap().clear();
        assert!(manager.sequence("Заказы").unwrap().is_empty());
    }
}
