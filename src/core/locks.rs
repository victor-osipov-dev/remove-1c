//! Managed data locks for multiuser work (1C "управляемые блокировки").
//!
//! A [`LockManager`] belongs to one lock space (infobase + data area). Owners
//! (sessions, transactions) take [`LockMode::Shared`] or [`LockMode::Exclusive`]
//! locks on a whole metadata object or on one record of it. Conflicts follow
//! the 1C model:
//!
//! * shared locks by different owners coexist;
//! * an exclusive lock excludes every other owner, shared or exclusive;
//! * a whole-object lock conflicts with every record lock of that object, and
//!   a record lock conflicts with the whole-object lock or the same record;
//! * locks of the same owner never conflict; a shared lock can be upgraded to
//!   exclusive when no other owner holds the object.
//!
//! The runtime is in-memory and single-threaded, so acquisition is immediate:
//! on conflict [`LockError::Conflict`] is returned instead of waiting. The
//! manager models who holds what, so a future server/session layer can decide
//! to wait or time out.

use std::collections::BTreeMap;
use std::fmt;

/// What is locked: a metadata object (`key == None`) or one of its records.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LockKey {
    pub object: String,
    /// Record key (catalog code, document number...); `None` locks the object.
    pub key: Option<String>,
}

impl LockKey {
    pub fn object(object: impl Into<String>) -> Self {
        Self {
            object: object.into(),
            key: None,
        }
    }

    pub fn record(object: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            object: object.into(),
            key: Some(key.into()),
        }
    }
}

impl fmt::Display for LockKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.key {
            Some(key) => write!(f, "{}.{}", self.object, key),
            None => write!(f, "{}", self.object),
        }
    }
}

/// Lock strength.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockMode {
    Shared,
    Exclusive,
}

impl fmt::Display for LockMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LockMode::Shared => f.write_str("shared"),
            LockMode::Exclusive => f.write_str("exclusive"),
        }
    }
}

/// Why a lock was not acquired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockError {
    /// Another owner holds a conflicting lock.
    Conflict { key: LockKey, owner: String },
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LockError::Conflict { key, owner } => {
                write!(f, "lock conflict on {} (held by {})", key, owner)
            }
        }
    }
}

impl std::error::Error for LockError {}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LockHolder {
    owner: String,
    mode: LockMode,
}

/// Locks of one lock space.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockManager {
    space: String,
    locks: BTreeMap<LockKey, Vec<LockHolder>>,
}

impl LockManager {
    pub fn new(space: impl Into<String>) -> Self {
        Self {
            space: space.into(),
            locks: BTreeMap::new(),
        }
    }

    pub fn space(&self) -> &str {
        &self.space
    }

    /// Takes a lock for `owner`. Re-entrant for the same owner: an existing
    /// shared lock is upgraded to exclusive, an exclusive lock stays.
    pub fn acquire(
        &mut self,
        owner: &str,
        key: LockKey,
        mode: LockMode,
    ) -> Result<(), LockError> {
        for (held_key, holders) in &self.locks {
            if !scopes_overlap(held_key, &key) {
                continue;
            }
            for holder in holders {
                if holder.owner == owner {
                    continue;
                }
                if mode == LockMode::Exclusive || holder.mode == LockMode::Exclusive {
                    return Err(LockError::Conflict {
                        key: held_key.clone(),
                        owner: holder.owner.clone(),
                    });
                }
            }
        }

        let holders = self.locks.entry(key).or_default();
        match holders.iter_mut().find(|h| h.owner == owner) {
            Some(holder) => {
                if mode == LockMode::Exclusive {
                    holder.mode = LockMode::Exclusive;
                }
            }
            None => holders.push(LockHolder {
                owner: owner.to_string(),
                mode,
            }),
        }
        Ok(())
    }

    /// Releases `owner`'s lock on `key`; `true` when something was released.
    pub fn release(&mut self, owner: &str, key: &LockKey) -> bool {
        let Some(holders) = self.locks.get_mut(key) else {
            return false;
        };
        let before = holders.len();
        holders.retain(|h| h.owner != owner);
        let released = holders.len() != before;
        if holders.is_empty() {
            self.locks.remove(key);
        }
        released
    }

    /// Releases every lock of `owner`; returns the number of locks released.
    pub fn release_all(&mut self, owner: &str) -> usize {
        let mut released = 0;
        self.locks.retain(|_, holders| {
            let before = holders.len();
            holders.retain(|h| h.owner != owner);
            released += before - holders.len();
            !holders.is_empty()
        });
        released
    }

    /// Locks held by `owner` (key and mode), sorted by key.
    pub fn held_by(&self, owner: &str) -> Vec<(LockKey, LockMode)> {
        self.locks
            .iter()
            .filter_map(|(key, holders)| {
                holders
                    .iter()
                    .find(|h| h.owner == owner)
                    .map(|h| (key.clone(), h.mode))
            })
            .collect()
    }

    /// Owners holding a lock on `key` (exact key, not the hierarchy).
    pub fn holders(&self, key: &LockKey) -> Vec<(String, LockMode)> {
        self.locks
            .get(key)
            .map(|holders| {
                holders
                    .iter()
                    .map(|h| (h.owner.clone(), h.mode))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Every held lock in key order with its holders (for inspection/API).
    pub fn all_locks(&self) -> Vec<(LockKey, Vec<(String, LockMode)>)> {
        self.locks
            .iter()
            .map(|(key, holders)| {
                (
                    key.clone(),
                    holders
                        .iter()
                        .map(|h| (h.owner.clone(), h.mode))
                        .collect(),
                )
            })
            .collect()
    }

    /// `true` when any owner holds a lock on `key`.
    pub fn is_locked(&self, key: &LockKey) -> bool {
        self.locks.get(key).map_or(false, |h| !h.is_empty())
    }

    pub fn is_empty(&self) -> bool {
        self.locks.is_empty()
    }

    /// Number of lock entries (distinct keys).
    pub fn lock_count(&self) -> usize {
        self.locks.len()
    }
}

/// Object-level locks cover every record; record locks cover the same record.
fn scopes_overlap(a: &LockKey, b: &LockKey) -> bool {
    a.object == b.object && (a.key.is_none() || b.key.is_none() || a.key == b.key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(manager: &mut LockManager, owner: &str, key: LockKey) -> Result<(), LockError> {
        manager.acquire(owner, key, LockMode::Shared)
    }

    fn exclusive(manager: &mut LockManager, owner: &str, key: LockKey) -> Result<(), LockError> {
        manager.acquire(owner, key, LockMode::Exclusive)
    }

    #[test]
    fn shared_locks_of_different_owners_coexist() {
        let mut manager = LockManager::new("base");
        let key = LockKey::record("Номенклатура", "001");
        shared(&mut manager, "session-a", key.clone()).unwrap();
        shared(&mut manager, "session-b", key.clone()).unwrap();
        assert!(manager.is_locked(&key));
        assert_eq!(manager.holders(&key).len(), 2);
        assert_eq!(manager.lock_count(), 1);
        assert_eq!(manager.space(), "base");
    }

    #[test]
    fn exclusive_lock_excludes_everyone_else() {
        let mut manager = LockManager::new("base");
        let key = LockKey::object("Заказы");
        exclusive(&mut manager, "session-a", key.clone()).unwrap();

        let err = shared(&mut manager, "session-b", key.clone()).unwrap_err();
        assert_eq!(
            err,
            LockError::Conflict {
                key: key.clone(),
                owner: "session-a".into(),
            }
        );
        assert!(err.to_string().contains("Заказы"));
        assert!(exclusive(&mut manager, "session-b", key.clone()).is_err());

        // The same owner may re-take its lock.
        exclusive(&mut manager, "session-a", key.clone()).unwrap();
        shared(&mut manager, "session-a", key.clone()).unwrap();
        assert_eq!(manager.holders(&key), vec![("session-a".into(), LockMode::Exclusive)]);
    }

    #[test]
    fn shared_lock_upgrades_when_alone() {
        let mut manager = LockManager::new("base");
        let key = LockKey::object("Справочник");
        shared(&mut manager, "a", key.clone()).unwrap();
        exclusive(&mut manager, "a", key.clone()).unwrap();
        assert_eq!(manager.holders(&key), vec![("a".into(), LockMode::Exclusive)]);

        // A second shared holder blocks the upgrade.
        let other = LockKey::object("Другой");
        shared(&mut manager, "b", other.clone()).unwrap();
        shared(&mut manager, "c", other.clone()).unwrap();
        assert!(exclusive(&mut manager, "b", other).is_err());
    }

    #[test]
    fn object_lock_covers_records_and_back() {
        let mut manager = LockManager::new("base");
        let object = LockKey::object("Заказы");
        let record = LockKey::record("Заказы", "00000001");
        let other_record = LockKey::record("Заказы", "00000002");

        exclusive(&mut manager, "a", object.clone()).unwrap();
        assert!(shared(&mut manager, "b", record.clone()).is_err());

        manager.release_all("a");
        exclusive(&mut manager, "a", record.clone()).unwrap();
        assert!(shared(&mut manager, "b", object.clone()).is_err());
        // Another record of the same object is free.
        shared(&mut manager, "b", other_record.clone()).unwrap();
        assert!(manager.is_locked(&other_record));
        assert!(!manager.is_locked(&object));
    }

    #[test]
    fn release_and_release_all() {
        let mut manager = LockManager::new("base");
        let key = LockKey::record("Номенклатура", "001");
        shared(&mut manager, "a", key.clone()).unwrap();
        shared(&mut manager, "b", key.clone()).unwrap();

        assert!(manager.release("a", &key));
        assert!(!manager.release("a", &key));
        assert_eq!(manager.holders(&key), vec![("b".into(), LockMode::Shared)]);

        exclusive(&mut manager, "b", LockKey::object("Документ")).unwrap();
        assert_eq!(manager.held_by("b").len(), 2);
        assert_eq!(manager.release_all("b"), 2);
        assert!(manager.is_empty());
        assert_eq!(manager.release_all("b"), 0);
    }

    #[test]
    fn all_locks_lists_held_keys_and_holders() {
        let mut manager = LockManager::new("base");
        let record = LockKey::record("Заказы", "00000001");
        shared(&mut manager, "a", record.clone()).unwrap();
        shared(&mut manager, "b", record.clone()).unwrap();
        exclusive(&mut manager, "a", LockKey::object("Склад")).unwrap();
        let all = manager.all_locks();
        assert_eq!(all.len(), 2);
        assert_eq!(all.iter().find(|(k, _)| *k == record).unwrap().1.len(), 2);
        assert_eq!(
            all.iter().find(|(k, _)| k.object == "Склад").unwrap().1,
            vec![("a".to_string(), LockMode::Exclusive)]
        );
    }
}
