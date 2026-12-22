//! Infobase sessions and per-session rights checks (1C "Сеансы").
//!
//! A [`SessionManager`] owns the authenticated users' rights
//! ([`RightsManager`]) and the open sessions. Opening a session validates the
//! user (exists and is not disabled) and the session limit, assigns a number
//! and records the application kind. Every session operation checks rights
//! through the user's roles.
//!
//! Password authentication is a separate layer: this module starts from an
//! already authenticated user name.

use crate::meta::rights::{Right, RightsManager};

use std::collections::BTreeMap;
use std::fmt;

/// Application a session belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    /// 1C:Enterprise (thick/thin client, web client).
    Enterprise,
    /// Configurator.
    Designer,
    /// Background/server job.
    Server,
}

impl SessionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionKind::Enterprise => "1C:Enterprise",
            SessionKind::Designer => "Configurator",
            SessionKind::Server => "Server",
        }
    }

    /// Parses a session kind from its API names (`1C:Enterprise`/`Enterprise`,
    /// `Configurator`/`Designer`, `Server`). Case-insensitive.
    pub fn parse(text: &str) -> Option<SessionKind> {
        match text.trim().to_lowercase().as_str() {
            "1c:enterprise" | "enterprise" | "1с:предприятие" | "предприятие" | "" => {
                Some(SessionKind::Enterprise)
            }
            "configurator" | "designer" | "конфигуратор" => Some(SessionKind::Designer),
            "server" | "сервер" => Some(SessionKind::Server),
            _ => None,
        }
    }
}

impl fmt::Display for SessionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One open (or closed) session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub number: u64,
    pub user: String,
    pub kind: SessionKind,
    pub started: String,
    pub last_activity: String,
    pub closed: bool,
}

impl Session {
    pub fn is_active(&self) -> bool {
        !self.closed
    }
}

/// Session management failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    UnknownUser(String),
    DisabledUser(String),
    SessionLimit { limit: usize },
    /// Estimated memory of all sessions (plus the shared base) would exceed
    /// the configured memory limit.
    MemoryLimit {
        limit: u64,
        used: u64,
        requested: u64,
    },
    UnknownSession(u64),
    AlreadyClosed(u64),
    AccessDenied {
        user: String,
        object: String,
        right: Right,
    },
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::UnknownUser(user) => write!(f, "unknown user '{}'", user),
            SessionError::DisabledUser(user) => write!(f, "user '{}' is disabled", user),
            SessionError::SessionLimit { limit } => {
                write!(f, "session limit reached ({})", limit)
            }
            SessionError::MemoryLimit {
                limit,
                used,
                requested,
            } => write!(
                f,
                "session memory limit reached (limit {} bytes, used {} bytes, requested {} bytes)",
                limit, used, requested
            ),
            SessionError::UnknownSession(number) => write!(f, "unknown session {}", number),
            SessionError::AlreadyClosed(number) => write!(f, "session {} is already closed", number),
            SessionError::AccessDenied {
                user,
                object,
                right,
            } => write!(
                f,
                "user '{}' has no right {} on '{}'",
                user, right, object
            ),
        }
    }
}

impl std::error::Error for SessionError {}

/// Open sessions of one infobase.
#[derive(Debug, Clone)]
pub struct SessionManager {
    rights: RightsManager,
    sessions: BTreeMap<u64, Session>,
    next_number: u64,
    max_sessions: usize,
    /// Estimated memory held exclusively by each active session.
    memory: BTreeMap<u64, u64>,
    /// Optional limit for shared base + all active sessions; 0 = unlimited.
    memory_limit: u64,
    /// Estimated footprint of the shared immutable base (counted once).
    shared_memory: u64,
}

impl SessionManager {
    /// Creates the manager; `max_sessions == 0` means unlimited.
    pub fn new(rights: RightsManager, max_sessions: usize) -> Self {
        Self {
            rights,
            sessions: BTreeMap::new(),
            next_number: 1,
            max_sessions,
            memory: BTreeMap::new(),
            memory_limit: 0,
            shared_memory: 0,
        }
    }

    /// Configure the optional memory limit (bytes, 0 = unlimited) and return
    /// the updated manager (builder style).
    pub fn with_memory_limit(mut self, limit_bytes: u64) -> Self {
        self.memory_limit = limit_bytes;
        self
    }

    pub fn memory_limit(&self) -> u64 {
        self.memory_limit
    }

    /// Sets the optional memory limit in bytes (`0` = unlimited).
    pub fn set_memory_limit(&mut self, limit_bytes: u64) {
        self.memory_limit = limit_bytes;
    }

    /// Records the estimated footprint of the shared base counted once in
    /// [`SessionManager::total_memory_bytes`].
    pub fn set_shared_memory(&mut self, bytes: u64) {
        self.shared_memory = bytes;
    }

    pub fn shared_memory(&self) -> u64 {
        self.shared_memory
    }

    /// Estimated memory of one session (0 when unknown).
    pub fn session_memory(&self, number: u64) -> u64 {
        self.memory.get(&number).copied().unwrap_or(0)
    }

    /// Estimated memory held exclusively by all active sessions.
    pub fn total_session_memory(&self) -> u64 {
        self.memory.values().copied().fold(0u64, u64::saturating_add)
    }

    /// Estimated total memory: shared base + all active sessions.
    pub fn total_memory_bytes(&self) -> u64 {
        self.shared_memory.saturating_add(self.total_session_memory())
    }

    /// Updates the estimated memory of an open session. Rejects the update
    /// (leaving the previous accounting intact) when the configured limit
    /// would be exceeded and returns zero-limit/bytes details as an error.
    pub fn set_session_memory(
        &mut self,
        number: u64,
        bytes: u64,
    ) -> Result<u64, SessionError> {
        let session = self
            .sessions
            .get(&number)
            .ok_or(SessionError::UnknownSession(number))?;
        if session.closed {
            return Err(SessionError::AlreadyClosed(number));
        }
        let previous = self.session_memory(number);
        let proposed = self
            .total_memory_bytes()
            .saturating_sub(previous)
            .saturating_add(bytes);
        if self.memory_limit > 0 && proposed > self.memory_limit {
            return Err(SessionError::MemoryLimit {
                limit: self.memory_limit,
                used: self.total_memory_bytes(),
                requested: bytes,
            });
        }
        self.memory.insert(number, bytes);
        Ok(proposed)
    }

    /// Checks whether `bytes` could be added to the current total without
    /// exceeding the memory limit (`Ok(())` when unlimited/fits).
    pub fn check_memory(&self, bytes: u64) -> Result<(), SessionError> {
        let proposed = self.total_memory_bytes().saturating_add(bytes);
        if self.memory_limit > 0 && proposed > self.memory_limit {
            Err(SessionError::MemoryLimit {
                limit: self.memory_limit,
                used: self.total_memory_bytes(),
                requested: bytes,
            })
        } else {
            Ok(())
        }
    }

    pub fn rights(&self) -> &RightsManager {
        &self.rights
    }

    pub fn rights_mut(&mut self) -> &mut RightsManager {
        &mut self.rights
    }

    pub fn max_sessions(&self) -> usize {
        self.max_sessions
    }

    /// Opens a session for an authenticated user and returns its number.
    pub fn open(
        &mut self,
        user: &str,
        kind: SessionKind,
        now: impl Into<String>,
    ) -> Result<u64, SessionError> {
        let now = now.into();
        if self.rights.has_users() {
            match self.rights.user(user) {
                None => return Err(SessionError::UnknownUser(user.into())),
                Some(u) if u.disabled => return Err(SessionError::DisabledUser(user.into())),
                Some(_) => {}
            }
        } else if user.trim().is_empty() {
            // Without registered users the caller authenticated the name
            // itself (demo/base compatibility), but an empty name is invalid.
            return Err(SessionError::UnknownUser(user.into()));
        }
        if self.max_sessions > 0 && self.active_sessions().len() >= self.max_sessions {
            return Err(SessionError::SessionLimit {
                limit: self.max_sessions,
            });
        }
        let number = self.next_number;
        self.next_number += 1;
        self.sessions.insert(
            number,
            Session {
                number,
                user: user.to_string(),
                kind,
                started: now.clone(),
                last_activity: now,
                closed: false,
            },
        );
        self.memory.insert(number, 0);
        Ok(number)
    }

    /// Closes the session and returns it.
    pub fn close(&mut self, number: u64) -> Result<Session, SessionError> {
        let session = self
            .sessions
            .get_mut(&number)
            .ok_or(SessionError::UnknownSession(number))?;
        if session.closed {
            return Err(SessionError::AlreadyClosed(number));
        }
        session.closed = true;
        // Closing releases the session's memory accounting immediately.
        self.memory.remove(&number);
        Ok(session.clone())
    }

    /// Updates the activity time of an open session.
    pub fn touch(&mut self, number: u64, now: impl Into<String>) -> Result<(), SessionError> {
        let session = self
            .sessions
            .get_mut(&number)
            .ok_or(SessionError::UnknownSession(number))?;
        if session.closed {
            return Err(SessionError::AlreadyClosed(number));
        }
        session.last_activity = now.into();
        Ok(())
    }

    pub fn session(&self, number: u64) -> Option<&Session> {
        self.sessions.get(&number)
    }

    /// Number of currently open sessions.
    pub fn active_count(&self) -> usize {
        self.sessions.values().filter(|s| s.is_active()).count()
    }

    /// Open sessions in number order.
    pub fn active_sessions(&self) -> Vec<&Session> {
        self.sessions.values().filter(|s| s.is_active()).collect()
    }

    /// Open sessions of one user.
    pub fn active_for_user(&self, user: &str) -> Vec<&Session> {
        let wanted = user.to_lowercase();
        self.active_sessions()
            .into_iter()
            .filter(|s| s.user.to_lowercase() == wanted)
            .collect()
    }

    /// Checks that the session is open and its user has `right` on `object`.
    pub fn check_right(
        &self,
        number: u64,
        object: &str,
        right: Right,
    ) -> Result<(), SessionError> {
        let session = self
            .sessions
            .get(&number)
            .ok_or(SessionError::UnknownSession(number))?;
        if session.closed {
            return Err(SessionError::AlreadyClosed(number));
        }
        // Without registered users the caller (server authentication layer)
        // already authenticated the session, matching `Db::has_right`.
        if !self.rights.has_users() {
            return Ok(());
        }
        if self.rights.has_right(&session.user, object, right) {
            Ok(())
        } else {
            Err(SessionError::AccessDenied {
                user: session.user.clone(),
                object: object.to_string(),
                right,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::rights::{Role, User};

    fn manager(max_sessions: usize) -> SessionManager {
        let mut rights = RightsManager::new();
        let mut reader = Role::new("Чтение");
        reader.grant_object("Номенклатура", Right::Read);
        rights.add_role(reader).unwrap();
        rights
            .add_user(User::new("Иванов").with_role("Чтение"))
            .unwrap();
        rights.add_user(User::new("Петров")).unwrap();
        rights
            .add_user(User::new("Уволенный").disabled())
            .unwrap();
        SessionManager::new(rights, max_sessions)
    }

    #[test]
    fn opens_numbers_and_closes_sessions() {
        let mut manager = manager(0);
        let first = manager
            .open("Иванов", SessionKind::Enterprise, "20260101120000")
            .unwrap();
        let second = manager
            .open("Петров", SessionKind::Designer, "20260101120100")
            .unwrap();
        assert_eq!((first, second), (1, 2));
        assert_eq!(manager.active_sessions().len(), 2);
        assert_eq!(manager.active_for_user("иванов").len(), 1);

        manager.touch(first, "20260101121000").unwrap();
        assert_eq!(
            manager.session(first).unwrap().last_activity,
            "20260101121000"
        );

        let closed = manager.close(first).unwrap();
        assert!(closed.closed);
        assert_eq!(manager.active_sessions().len(), 1);
        assert_eq!(manager.close(first), Err(SessionError::AlreadyClosed(first)));
        assert_eq!(manager.close(99), Err(SessionError::UnknownSession(99)));
        assert_eq!(
            manager.touch(first, "20260101122000"),
            Err(SessionError::AlreadyClosed(first))
        );
    }

    #[test]
    fn validates_user_and_session_limit() {
        let mut manager = manager(1);
        assert_eq!(
            manager.open("Нет", SessionKind::Enterprise, "t"),
            Err(SessionError::UnknownUser("Нет".into()))
        );
        assert_eq!(
            manager.open("Уволенный", SessionKind::Enterprise, "t"),
            Err(SessionError::DisabledUser("Уволенный".into()))
        );
        manager
            .open("Иванов", SessionKind::Enterprise, "t")
            .unwrap();
        assert_eq!(
            manager.open("Петров", SessionKind::Enterprise, "t"),
            Err(SessionError::SessionLimit { limit: 1 })
        );
        manager.close(1).unwrap();
        assert!(manager
            .open("Петров", SessionKind::Enterprise, "t")
            .is_ok());
    }

    #[test]
    fn checks_rights_through_the_session() {
        let mut manager = manager(0);
        let ivanov = manager
            .open("Иванов", SessionKind::Enterprise, "t")
            .unwrap();
        let petrov = manager
            .open("Петров", SessionKind::Enterprise, "t")
            .unwrap();

        manager
            .check_right(ivanov, "Номенклатура", Right::Read)
            .unwrap();
        assert_eq!(
            manager.check_right(ivanov, "Номенклатура", Right::Update),
            Err(SessionError::AccessDenied {
                user: "Иванов".into(),
                object: "Номенклатура".into(),
                right: Right::Update,
            })
        );
        assert!(matches!(
            manager.check_right(petrov, "Номенклатура", Right::Read),
            Err(SessionError::AccessDenied { .. })
        ));
        assert_eq!(
            manager.check_right(99, "Номенклатура", Right::Read),
            Err(SessionError::UnknownSession(99))
        );

        manager.close(ivanov).unwrap();
        assert_eq!(
            manager.check_right(ivanov, "Номенклатура", Right::Read),
            Err(SessionError::AlreadyClosed(ivanov))
        );
    }

    #[test]
    fn no_users_mode_accepts_authenticated_names_and_is_unlimited() {
        let mut manager = SessionManager::new(RightsManager::new(), 0);
        assert_eq!(
            manager.open("", SessionKind::Enterprise, "t"),
            Err(SessionError::UnknownUser(String::new()))
        );
        let first = manager.open("Иванов", SessionKind::Enterprise, "t").unwrap();
        let second = manager.open("Петров", SessionKind::Server, "t").unwrap();
        assert_eq!((first, second), (1, 2));
        assert_eq!(manager.active_count(), 2);
        manager
            .check_right(first, "ЛюбойОбъект", Right::Administration)
            .unwrap();
        manager.close(first).unwrap();
        assert_eq!(manager.active_count(), 1);
        assert_eq!(
            manager.check_right(first, "ЛюбойОбъект", Right::Read),
            Err(SessionError::AlreadyClosed(first))
        );
    }

    #[test]
    fn session_memory_accounting_enforces_limit_and_releases_on_close() {
        let mut manager = manager(0).with_memory_limit(1000);
        manager.set_shared_memory(400);
        let a = manager
            .open("Иванов", SessionKind::Enterprise, "t")
            .unwrap();
        let b = manager
            .open("Петров", SessionKind::Enterprise, "t")
            .unwrap();
        assert_eq!(manager.shared_memory(), 400);
        assert_eq!(manager.total_memory_bytes(), 400);

        // 400 shared + 300 + 300 fits exactly.
        assert_eq!(manager.set_session_memory(a, 300).unwrap(), 700);
        assert_eq!(manager.set_session_memory(b, 300).unwrap(), 1000);
        assert_eq!(manager.session_memory(a), 300);
        assert_eq!(manager.total_session_memory(), 600);
        assert_eq!(manager.total_memory_bytes(), 1000);
        assert!(manager.check_memory(0).is_ok());
        assert_eq!(
            manager.check_memory(1),
            Err(SessionError::MemoryLimit {
                limit: 1000,
                used: 1000,
                requested: 1,
            })
        );

        // Growing a session beyond the limit is rejected and its previous
        // accounting stays intact.
        assert_eq!(
            manager.set_session_memory(a, 301),
            Err(SessionError::MemoryLimit {
                limit: 1000,
                used: 1000,
                requested: 301,
            })
        );
        assert_eq!(manager.session_memory(a), 300);

        // Replacing a session's estimate only counts the delta.
        assert_eq!(manager.set_session_memory(a, 250).unwrap(), 950);

        // Closing releases that session's memory immediately.
        manager.close(b).unwrap();
        assert_eq!(manager.session_memory(b), 0);
        assert_eq!(manager.total_session_memory(), 250);
        assert_eq!(manager.total_memory_bytes(), 650);
        assert!(manager.check_memory(350).is_ok());
        assert_eq!(
            manager.check_memory(351),
            Err(SessionError::MemoryLimit {
                limit: 1000,
                used: 650,
                requested: 351,
            })
        );

        // Unknown/closed sessions cannot be updated; unlimited (0) accepts all.
        assert_eq!(
            manager.set_session_memory(b, 1),
            Err(SessionError::AlreadyClosed(b))
        );
        assert_eq!(
            manager.set_session_memory(99, 1),
            Err(SessionError::UnknownSession(99))
        );
        let mut unlimited = SessionManager::new(RightsManager::new(), 0);
        let n = unlimited
            .open("Иванов", SessionKind::Enterprise, "t")
            .unwrap();
        assert_eq!(unlimited.set_session_memory(n, u64::MAX).unwrap(), u64::MAX);
        assert_eq!(unlimited.memory_limit(), 0);
        assert!(unlimited.check_memory(u64::MAX).is_ok());
    }

    #[test]
    fn parses_session_kind_names() {
        assert_eq!(SessionKind::parse("enterprise"), Some(SessionKind::Enterprise));
        assert_eq!(SessionKind::parse("1C:Enterprise"), Some(SessionKind::Enterprise));
        assert_eq!(SessionKind::parse("Конфигуратор"), Some(SessionKind::Designer));
        assert_eq!(SessionKind::parse("SERVER"), Some(SessionKind::Server));
        assert_eq!(SessionKind::parse(""), Some(SessionKind::Enterprise));
        assert_eq!(SessionKind::parse("web"), None);
    }
}
