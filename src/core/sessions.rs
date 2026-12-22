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
}

impl SessionManager {
    /// Creates the manager; `max_sessions == 0` means unlimited.
    pub fn new(rights: RightsManager, max_sessions: usize) -> Self {
        Self {
            rights,
            sessions: BTreeMap::new(),
            next_number: 1,
            max_sessions,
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
    fn parses_session_kind_names() {
        assert_eq!(SessionKind::parse("enterprise"), Some(SessionKind::Enterprise));
        assert_eq!(SessionKind::parse("1C:Enterprise"), Some(SessionKind::Enterprise));
        assert_eq!(SessionKind::parse("Конфигуратор"), Some(SessionKind::Designer));
        assert_eq!(SessionKind::parse("SERVER"), Some(SessionKind::Server));
        assert_eq!(SessionKind::parse(""), Some(SessionKind::Enterprise));
        assert_eq!(SessionKind::parse("web"), None);
    }
}
