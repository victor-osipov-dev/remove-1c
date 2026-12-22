//! Event log (1C "журнал регистрации"): an in-memory journal of infobase
//! events with severity, session, metadata object and free-form data/comment.
//!
//! The log is a bounded ring buffer: once `capacity` entries are stored, the
//! oldest ones are dropped. Entries are kept in chronological order and can be
//! filtered (level, user, event, metadata object, date range) for display.
//! Persisting the log into `1Cv8.1CD` tables is a separate slice.

use std::collections::VecDeque;
use std::fmt;

/// Severity of an event log entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EventLevel {
    Information,
    Warning,
    Error,
}

impl EventLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            EventLevel::Information => "Information",
            EventLevel::Warning => "Warning",
            EventLevel::Error => "Error",
        }
    }

    /// Parses a level name case-insensitively (`Information`, `Warning`,
    /// `Error`, also Russian `Информация`/`Предупреждение`/`Ошибка`).
    pub fn parse(text: &str) -> Option<EventLevel> {
        match text.trim().to_lowercase().as_str() {
            "information" | "info" | "информация" => Some(EventLevel::Information),
            "warning" | "warn" | "предупреждение" => Some(EventLevel::Warning),
            "error" | "ошибка" => Some(EventLevel::Error),
            _ => None,
        }
    }
}

impl fmt::Display for EventLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One logged event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventLogEntry {
    /// Timestamp text (`ГГГГММДДЧЧММСС` or `ГГГГ-ММ-ДД ЧЧ:ММ:СС`); lexical order
    /// is used for date-range filtering.
    pub date: String,
    pub level: EventLevel,
    /// Event name, e.g. `Данные.Запись` or `Сеанс.Начало`.
    pub event: String,
    pub user: String,
    /// Metadata object the event refers to (empty when none).
    pub metadata: String,
    /// Data presentation (document number, value...).
    pub data: String,
    pub comment: String,
    /// Session number that produced the event.
    pub session: u64,
}

impl EventLogEntry {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        date: impl Into<String>,
        level: EventLevel,
        event: impl Into<String>,
        user: impl Into<String>,
        metadata: impl Into<String>,
        data: impl Into<String>,
        comment: impl Into<String>,
        session: u64,
    ) -> Self {
        Self {
            date: date.into(),
            level,
            event: event.into(),
            user: user.into(),
            metadata: metadata.into(),
            data: data.into(),
            comment: comment.into(),
            session,
        }
    }
}

impl fmt::Display for EventLogEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {} {}", self.date, self.level, self.event, self.user)?;
        if !self.metadata.is_empty() {
            write!(f, " {}", self.metadata)?;
        }
        if !self.data.is_empty() {
            write!(f, " {}", self.data)?;
        }
        if !self.comment.is_empty() {
            write!(f, ": {}", self.comment)?;
        }
        Ok(())
    }
}

/// Criteria for [`EventLog::entries_filtered`]. Empty fields match everything;
/// text fields match case-insensitive substrings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventLogFilter {
    pub level: Option<EventLevel>,
    pub user: Option<String>,
    pub event: Option<String>,
    pub metadata: Option<String>,
    /// Inclusive lower bound on `date` (lexical).
    pub from: Option<String>,
    /// Inclusive upper bound on `date` (lexical).
    pub to: Option<String>,
}

impl EventLogFilter {
    fn matches(&self, entry: &EventLogEntry) -> bool {
        if let Some(level) = self.level {
            if entry.level != level {
                return false;
            }
        }
        let contains = |field: &str, pattern: &Option<String>| match pattern {
            Some(pattern) => field.to_lowercase().contains(&pattern.to_lowercase()),
            None => true,
        };
        if !contains(&entry.user, &self.user)
            || !contains(&entry.event, &self.event)
            || !contains(&entry.metadata, &self.metadata)
        {
            return false;
        }
        if let Some(from) = &self.from {
            if entry.date < *from {
                return false;
            }
        }
        if let Some(to) = &self.to {
            if entry.date > *to {
                return false;
            }
        }
        true
    }
}

/// Bounded in-memory event log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventLog {
    entries: VecDeque<EventLogEntry>,
    capacity: usize,
}

impl EventLog {
    /// Creates a log keeping at most `capacity` entries (at least 1).
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Appends an entry, dropping the oldest ones beyond capacity.
    pub fn record(&mut self, entry: EventLogEntry) {
        while self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    /// Convenience constructor for [`EventLog::record`].
    #[allow(clippy::too_many_arguments)]
    pub fn write(
        &mut self,
        date: impl Into<String>,
        level: EventLevel,
        event: impl Into<String>,
        user: impl Into<String>,
        metadata: impl Into<String>,
        data: impl Into<String>,
        comment: impl Into<String>,
        session: u64,
    ) {
        self.record(EventLogEntry::new(
            date, level, event, user, metadata, data, comment, session,
        ));
    }

    /// Entries in chronological order (oldest first).
    pub fn entries(&self) -> impl Iterator<Item = &EventLogEntry> {
        self.entries.iter()
    }

    /// The newest `count` entries, still in chronological order.
    pub fn recent(&self, count: usize) -> Vec<&EventLogEntry> {
        let skip = self.entries.len().saturating_sub(count);
        self.entries.iter().skip(skip).collect()
    }

    /// Entries matching `filter`, in chronological order.
    pub fn entries_filtered(&self, filter: &EventLogFilter) -> Vec<&EventLogEntry> {
        self.entries.iter().filter(|e| filter.matches(e)).collect()
    }

    /// Number of entries per level: `[Information, Warning, Error]`.
    pub fn level_counts(&self) -> [usize; 3] {
        let mut counts = [0; 3];
        for entry in &self.entries {
            counts[entry.level as usize] += 1;
        }
        counts
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(date: &str, level: EventLevel, event: &str, user: &str, metadata: &str) -> EventLogEntry {
        EventLogEntry::new(date, level, event, user, metadata, "", "", 1)
    }

    #[test]
    fn records_in_order_and_keeps_the_newest() {
        let mut log = EventLog::new(2);
        assert!(log.is_empty());
        log.record(entry("20260101000000", EventLevel::Information, "A", "u", ""));
        log.record(entry("20260102000000", EventLevel::Warning, "B", "u", ""));
        log.record(entry("20260103000000", EventLevel::Error, "C", "u", ""));

        assert_eq!(log.len(), 2);
        assert_eq!(log.capacity(), 2);
        let events: Vec<&str> = log.entries().map(|e| e.event.as_str()).collect();
        assert_eq!(events, vec!["B", "C"]);
        let recent: Vec<&str> = log.recent(1).iter().map(|e| e.event.as_str()).collect();
        assert_eq!(recent, vec!["C"]);
        assert_eq!(log.level_counts(), [0, 1, 1]);
    }

    #[test]
    fn filters_by_level_text_and_period() {
        let mut log = EventLog::new(10);
        log.write(
            "20260101000000",
            EventLevel::Information,
            "Данные.Запись",
            "Иванов",
            "Заказы",
            "00000001",
            "ok",
            1,
        );
        log.write(
            "20260102000000",
            EventLevel::Warning,
            "Данные.Запись",
            "Петров",
            "Заказы",
            "00000002",
            "проверить",
            2,
        );
        log.write(
            "20260103000000",
            EventLevel::Error,
            "Сеанс.Завершение",
            "Иванов",
            "",
            "",
            "timeout",
            1,
        );

        let by_level = EventLogFilter {
            level: Some(EventLevel::Error),
            ..Default::default()
        };
        assert_eq!(log.entries_filtered(&by_level).len(), 1);

        let by_user = EventLogFilter {
            user: Some("иванов".into()),
            ..Default::default()
        };
        assert_eq!(log.entries_filtered(&by_user).len(), 2);

        let by_metadata = EventLogFilter {
            metadata: Some("заказ".into()),
            ..Default::default()
        };
        assert_eq!(log.entries_filtered(&by_metadata).len(), 2);

        let period = EventLogFilter {
            from: Some("20260102000000".into()),
            to: Some("20260102000000".into()),
            ..Default::default()
        };
        let found = log.entries_filtered(&period);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].user, "Петров");

        let all = EventLogFilter::default();
        assert_eq!(log.entries_filtered(&all).len(), 3);
    }

    #[test]
    fn display_and_clear() {
        let entry = EventLogEntry::new(
            "20260101000000",
            EventLevel::Warning,
            "Данные.Запись",
            "Иванов",
            "Заказы",
            "00000001",
            "проверить",
            7,
        );
        assert_eq!(
            entry.to_string(),
            "20260101000000 Warning Данные.Запись Иванов Заказы 00000001: проверить"
        );
        assert_eq!(EventLevel::Error.to_string(), "Error");

        let mut log = EventLog::new(5);
        log.record(entry);
        log.clear();
        assert!(log.is_empty());
        assert_eq!(log.level_counts(), [0, 0, 0]);
        assert_eq!(EventLevel::parse("warning"), Some(EventLevel::Warning));
        assert_eq!(EventLevel::parse("Ошибка"), Some(EventLevel::Error));
        assert_eq!(EventLevel::parse("unknown"), None);
    }

    #[test]
    fn db_writes_are_logged() {
        use crate::meta::demo::demo_configuration;

        let mut db = crate::core::Db::new(demo_configuration());
        db.set_session_context("Иванов", "20260101120000");

        let reference = db
            .create_catalog_item("Номенклатура", "", "Товар")
            .unwrap();
        let last = db.event_log.entries().last().unwrap();
        assert_eq!(last.event, "Данные.Добавление");
        assert_eq!(last.level, EventLevel::Information);
        assert_eq!(last.user, "Иванов");
        assert_eq!(last.date, "20260101120000");
        assert_eq!(last.metadata, "Номенклатура");
        assert_eq!(last.data, reference.key);

        let document = db.new_document("Заказы").unwrap();
        let number = db.save_document("Заказы", document).unwrap();
        let last = db.event_log.entries().last().unwrap();
        assert_eq!(last.event, "Данные.Запись");
        assert_eq!(last.data, number);

        db.post_document("Заказы", &number).unwrap();
        assert_eq!(
            db.event_log.entries().last().unwrap().event,
            "Данные.Проведение"
        );

        db.unpost_document("Заказы", &number).unwrap();
        assert_eq!(
            db.event_log.entries().last().unwrap().event,
            "Данные.ОтменаПроведения"
        );

        db.delete_catalog_item("Номенклатура", &reference.key)
            .unwrap();
        assert_eq!(
            db.event_log.entries().last().unwrap().event,
            "Данные.Удаление"
        );
        assert_eq!(db.event_log.len(), 5);
    }
}
