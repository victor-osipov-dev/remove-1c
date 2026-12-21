//! Roles, object rights and users (1C "Роли", "Права", "Пользователи").
//!
//! A [`Role`] grants [`Right`]s on metadata objects (and global rights such as
//! administration). A [`User`] gets rights through the roles assigned to it;
//! [`RightsManager`] stores roles and users and answers effective-rights
//! questions the way a session does:
//!
//! * rights of all roles are united;
//! * [`Right::Administration`] grants every right on every object;
//! * disabled and unknown users have no rights;
//! * names are matched case-insensitively (1C identifiers).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::Configuration;

/// Well-known 1C right GUIDs from role rights files (`CONFIG/<role_guid>.0`).
///
/// Verified meanings:
/// * [`RIGHT_GUID_READ`] — «Чтение» on catalogs/documents/registers; the same
///   GUID is also the base «Просмотр»/«Использование» right of reports and
///   data processors, so it maps to [`Right::Read`] for every object kind.
/// * [`RIGHT_GUID_VIEW`] — «Просмотр» (view only, without data read). The model
///   has no separate `View` right, so it conservatively maps to [`Right::Read`].
/// * [`RIGHT_GUID_INSERT`] — «Добавление» → [`Right::Insert`].
/// * [`RIGHT_GUID_UPDATE`] — «Изменение» → [`Right::Update`].
///
/// Other right GUIDs are deliberately not mapped: the GUIDs for «Удаление»
/// (Delete), «Проведение» (Post), administration and other platform rights
/// (for example `fb88c756-…` for interactive deletion) have not been verified
/// against real role files, so role decoding ignores them instead of inventing
/// a meaning. They can still be granted explicitly through the model API.
pub const RIGHT_GUID_READ: &str = "aa6448f2-be0f-42ea-ba26-1af7f52b5b65";
pub const RIGHT_GUID_VIEW: &str = "b5f861d3-d9c5-45ec-98bf-0ed4d489a351";
pub const RIGHT_GUID_INSERT: &str = "33200740-82b0-4de7-8556-d3fb25ca4328";
pub const RIGHT_GUID_UPDATE: &str = "287b74b8-3a66-4a76-ba27-4f1f6a93770e";

/// Metadata class code of a role descriptor in `Configuration::metadata_refs`.
const ROLE_METADATA_KIND_CODE: i64 = 6;

/// Maps a 1C right GUID (case-insensitive) to a model [`Right`].
///
/// Returns `None` for GUIDs whose meaning has not been verified; see the
/// module-level note on [`RIGHT_GUID_READ`] for the known set.
pub fn right_from_guid(guid: &str) -> Option<Right> {
    let guid = guid.trim();
    if guid.eq_ignore_ascii_case(RIGHT_GUID_READ) || guid.eq_ignore_ascii_case(RIGHT_GUID_VIEW) {
        Some(Right::Read)
    } else if guid.eq_ignore_ascii_case(RIGHT_GUID_INSERT) {
        Some(Right::Insert)
    } else if guid.eq_ignore_ascii_case(RIGHT_GUID_UPDATE) {
        Some(Right::Update)
    } else {
        None
    }
}

/// Maps a model [`Right`] back to its 1C right GUID.
///
/// Only rights whose GUIDs have been verified are mapped (`Read`, `Insert`,
/// `Update`); `Delete`, `Post` and `Administration` return `None`.
pub fn right_to_guid(right: Right) -> Option<&'static str> {
    match right {
        Right::Read => Some(RIGHT_GUID_READ),
        Right::Insert => Some(RIGHT_GUID_INSERT),
        Right::Update => Some(RIGHT_GUID_UPDATE),
        Right::Delete | Right::Post | Right::Administration => None,
    }
}

/// Role names that mean full access to the infobase. Compared
/// case-insensitively and ignoring spaces/underscores/hyphens, so
/// «ПолныеПрава» and «Полные права» are the same role.
const ADMIN_ROLE_NAMES: [&str; 3] = [
    "полныеправа",
    "администраторсистемы",
    "администратор",
];

pub fn is_admin_role_name(name: &str) -> bool {
    let normalized: String = name
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_' && *c != '-')
        .flat_map(|c| c.to_lowercase())
        .collect();
    ADMIN_ROLE_NAMES.contains(&normalized.as_str())
}

/// Object/global right.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Right {
    Read,
    Insert,
    Update,
    Delete,
    Post,
    /// Administrative right: grants every other right.
    Administration,
}

impl Right {
    pub fn all() -> [Right; 6] {
        [
            Right::Read,
            Right::Insert,
            Right::Update,
            Right::Delete,
            Right::Post,
            Right::Administration,
        ]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Right::Read => "Read",
            Right::Insert => "Insert",
            Right::Update => "Update",
            Right::Delete => "Delete",
            Right::Post => "Post",
            Right::Administration => "Administration",
        }
    }

    /// Parses a right name case-insensitively: the canonical English names
    /// (`Read`, `Insert`, ...) and the Russian 1C aliases (`Чтение`,
    /// `Добавление`, ...).
    pub fn parse(name: &str) -> Option<Right> {
        let lower = name.trim().to_lowercase();
        match lower.as_str() {
            "read" | "чтение" => Some(Right::Read),
            "insert" | "добавление" => Some(Right::Insert),
            "update" | "изменение" => Some(Right::Update),
            "delete" | "удаление" => Some(Right::Delete),
            "post" | "проведение" => Some(Right::Post),
            "administration" | "администрирование" => Some(Right::Administration),
            _ => None,
        }
    }
}

impl fmt::Display for Right {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A named set of rights.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Role {
    pub name: String,
    /// Metadata object name -> granted rights.
    pub objects: BTreeMap<String, BTreeSet<Right>>,
    /// Rights not tied to one object (administration, sessions, ...).
    pub global: BTreeSet<Right>,
}

impl Role {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            objects: BTreeMap::new(),
            global: BTreeSet::new(),
        }
    }

    pub fn grant_object(&mut self, object: impl Into<String>, right: Right) -> &mut Self {
        self.objects.entry(object.into()).or_default().insert(right);
        self
    }

    pub fn revoke_object(&mut self, object: &str, right: Right) -> bool {
        let Some(rights) = self.objects.get_mut(object) else {
            return false;
        };
        let removed = rights.remove(&right);
        if rights.is_empty() {
            self.objects.remove(object);
        }
        removed
    }

    pub fn grant(&mut self, right: Right) -> &mut Self {
        self.global.insert(right);
        self
    }

    /// `true` when this role alone allows `right` on `object`.
    pub fn has_object_right(&self, object: &str, right: Right) -> bool {
        if self.global.contains(&Right::Administration) {
            return true;
        }
        if self.global.contains(&right) {
            return true;
        }
        self.object_rights(object)
            .map(|rights| rights.contains(&right))
            .unwrap_or(false)
    }

    fn object_rights(&self, object: &str) -> Option<&BTreeSet<Right>> {
        self.objects.get(object).or_else(|| {
            let wanted = object.to_lowercase();
            self.objects
                .iter()
                .find(|(name, _)| name.to_lowercase() == wanted)
                .map(|(_, rights)| rights)
        })
    }
}

/// A user of the infobase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: String,
    pub full_name: String,
    /// Assigned role names.
    pub roles: Vec<String>,
    pub disabled: bool,
}

impl User {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            full_name: String::new(),
            roles: Vec::new(),
            disabled: false,
        }
    }

    pub fn with_full_name(mut self, full_name: impl Into<String>) -> Self {
        self.full_name = full_name.into();
        self
    }

    pub fn with_role(mut self, role: impl Into<String>) -> Self {
        self.roles.push(role.into());
        self
    }

    pub fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }
}

/// Role/user management error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RightsError {
    EmptyName(&'static str),
    DuplicateRole(String),
    DuplicateUser(String),
    UnknownRole(String),
}

impl fmt::Display for RightsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RightsError::EmptyName(kind) => write!(f, "{} name must not be empty", kind),
            RightsError::DuplicateRole(name) => write!(f, "duplicate role '{}'", name),
            RightsError::DuplicateUser(name) => write!(f, "duplicate user '{}'", name),
            RightsError::UnknownRole(name) => write!(f, "unknown role '{}'", name),
        }
    }
}

impl std::error::Error for RightsError {}

/// Roles and users of an infobase, with case-insensitive name lookup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RightsManager {
    /// Normalized name -> role.
    roles: BTreeMap<String, Role>,
    /// Normalized name -> user.
    users: BTreeMap<String, User>,
}

impl RightsManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds the rights model from a loaded configuration.
    ///
    /// * Roles are created for every role descriptor in `config.metadata_refs`
    ///   (class code 6) and for every [`super::RoleRights`] entry found in
    ///   `config.object_extras[*].rights`, even when no known right GUID is
    ///   present.
    /// * For each role entry on an object, known right GUIDs are mapped via
    ///   [`right_from_guid`] and granted on the object named by the
    ///   `object_extras` key. Unknown GUIDs are ignored.
    /// * Roles whose name is an administrator role («ПолныеПрава»,
    ///   «АдминистраторСистемы», «Администратор», case/space-insensitive)
    ///   receive the global [`Right::Administration`], which grants every
    ///   right on every object.
    ///
    /// The configuration does not contain infobase users, so the returned
    /// manager has no users; register them with [`Self::add_user`] or
    /// [`Self::add_user_with_roles`] (or use
    /// [`Self::from_configuration_with_users`]).
    pub fn from_configuration(config: &Configuration) -> Self {
        let mut manager = RightsManager::new();
        for meta in &config.metadata_refs {
            if meta.kind_code == ROLE_METADATA_KIND_CODE && !meta.name.trim().is_empty() {
                manager.ensure_role(&meta.name);
            }
        }
        // `object_extras` is a HashMap: iterate objects in a stable order.
        let mut extras: Vec<(&String, &super::ObjectExtras)> =
            config.object_extras.iter().collect();
        extras.sort_by(|a, b| a.0.cmp(b.0));
        for (object_name, object_extras) in extras {
            for role_rights in &object_extras.rights {
                if role_rights.role_name.trim().is_empty() {
                    continue;
                }
                let role = manager.ensure_role(&role_rights.role_name);
                for guid in &role_rights.granted_rights {
                    if let Some(right) = right_from_guid(guid) {
                        role.grant_object(object_name.clone(), right);
                    }
                }
            }
        }
        manager
    }

    /// Builds the rights model from `config` and registers `users` on it.
    /// Fails with the same errors as [`Self::add_user`] if a user has an empty
    /// or duplicate name or references an unknown role.
    pub fn from_configuration_with_users(
        config: &Configuration,
        users: impl IntoIterator<Item = User>,
    ) -> Result<Self, RightsError> {
        let mut manager = Self::from_configuration(config);
        for user in users {
            manager.add_user(user)?;
        }
        Ok(manager)
    }

    /// Returns the role with this name (case-insensitive), creating it when it
    /// does not exist yet. Administrator roles get global
    /// [`Right::Administration`] on creation.
    fn ensure_role(&mut self, name: &str) -> &mut Role {
        let name = name.trim();
        let key = name.to_lowercase();
        if !self.roles.contains_key(&key) {
            let mut role = Role::new(name);
            if is_admin_role_name(name) {
                role.grant(Right::Administration);
            }
            self.roles.insert(key.clone(), role);
        }
        self.roles
            .get_mut(&key)
            .expect("role was inserted above")
    }

    pub fn add_role(&mut self, role: Role) -> Result<(), RightsError> {
        if role.name.trim().is_empty() {
            return Err(RightsError::EmptyName("role"));
        }
        let key = role.name.to_lowercase();
        if self.roles.contains_key(&key) {
            return Err(RightsError::DuplicateRole(role.name));
        }
        self.roles.insert(key, role);
        Ok(())
    }

    pub fn remove_role(&mut self, name: &str) -> Option<Role> {
        self.roles.remove(&name.to_lowercase())
    }

    pub fn role(&self, name: &str) -> Option<&Role> {
        self.roles.get(&name.to_lowercase())
    }

    pub fn role_mut(&mut self, name: &str) -> Option<&mut Role> {
        self.roles.get_mut(&name.to_lowercase())
    }

    pub fn role_names(&self) -> Vec<&str> {
        self.roles.values().map(|r| r.name.as_str()).collect()
    }

    pub fn add_user(&mut self, user: User) -> Result<(), RightsError> {
        if user.name.trim().is_empty() {
            return Err(RightsError::EmptyName("user"));
        }
        let key = user.name.to_lowercase();
        if self.users.contains_key(&key) {
            return Err(RightsError::DuplicateUser(user.name));
        }
        for role in &user.roles {
            if self.role(role).is_none() {
                return Err(RightsError::UnknownRole(role.clone()));
            }
        }
        self.users.insert(key, user);
        Ok(())
    }

    /// Registers a user assigned to the given roles. Convenience wrapper around
    /// [`Self::add_user`] for callers that only have a user name and role
    /// names (for example after building roles from a configuration).
    pub fn add_user_with_roles<I, S>(
        &mut self,
        name: impl Into<String>,
        roles: I,
    ) -> Result<(), RightsError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut user = User::new(name);
        for role in roles {
            user.roles.push(role.as_ref().to_string());
        }
        self.add_user(user)
    }

    pub fn remove_user(&mut self, name: &str) -> Option<User> {
        self.users.remove(&name.to_lowercase())
    }

    pub fn user(&self, name: &str) -> Option<&User> {
        self.users.get(&name.to_lowercase())
    }

    pub fn user_mut(&mut self, name: &str) -> Option<&mut User> {
        self.users.get_mut(&name.to_lowercase())
    }

    pub fn user_names(&self) -> Vec<&str> {
        self.users.values().map(|u| u.name.as_str()).collect()
    }

    /// `true` when at least one user is registered.
    pub fn has_users(&self) -> bool {
        !self.users.is_empty()
    }

    /// Finds an existing, enabled user by name (case-insensitive) and returns
    /// the canonical user record. Disabled users are not returned.
    pub fn authenticate(&self, name: &str) -> Option<&User> {
        let user = self.user(name)?;
        if user.disabled {
            None
        } else {
            Some(user)
        }
    }

    /// Rights of a user on one object from every assigned role.
    pub fn effective_rights(&self, user: &str, object: &str) -> BTreeSet<Right> {
        let mut rights = BTreeSet::new();
        let Some(user) = self.user(user) else {
            return rights;
        };
        if user.disabled {
            return rights;
        }
        for role_name in &user.roles {
            let Some(role) = self.role(role_name) else {
                continue;
            };
            for right in Right::all() {
                if role.has_object_right(object, right) {
                    rights.insert(right);
                }
            }
        }
        rights
    }

    /// `true` when the user may perform `right` on `object`.
    pub fn has_right(&self, user: &str, object: &str, right: Right) -> bool {
        self.effective_rights(user, object).contains(&right)
    }

    /// Global rights (not tied to an object) of a user.
    pub fn global_rights(&self, user: &str) -> BTreeSet<Right> {
        let mut rights = BTreeSet::new();
        let Some(user) = self.user(user) else {
            return rights;
        };
        if user.disabled {
            return rights;
        }
        for role_name in &user.roles {
            if let Some(role) = self.role(role_name) {
                rights.extend(role.global.iter().copied());
            }
        }
        if rights.contains(&Right::Administration) {
            rights.extend(Right::all());
        }
        rights
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{MetadataObject, MetadataRef, ObjectExtras, ObjectKind, RoleRights};
    use std::collections::HashMap;

    const RIGHT_UNKNOWN_DELETE: &str = "fb88c756-0000-0000-0000-000000000000";
    const RIGHT_UNKNOWN_OTHER: &str = "99999999-9999-9999-9999-999999999999";

    fn metadata_object(name: &str, kind: ObjectKind) -> MetadataObject {
        MetadataObject {
            name: name.into(),
            synonym: name.into(),
            kind,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        }
    }

    fn role_rights(role_guid: &str, role_name: &str, granted: &[&str]) -> RoleRights {
        RoleRights {
            role_guid: role_guid.into(),
            role_name: role_name.into(),
            granted_rights: granted.iter().map(|g| (*g).to_string()).collect(),
        }
    }

    /// Synthetic configuration with three objects, several roles (including
    /// «ПолныеПрава») and unknown right GUIDs.
    fn configuration_with_roles() -> Configuration {
        let mut object_extras = HashMap::new();
        object_extras.insert(
            "Номенклатура".into(),
            ObjectExtras {
                rights: vec![
                    role_rights("r-read", "ЧтениеСправочников", &[RIGHT_GUID_READ]),
                    role_rights(
                        "r-store",
                        "Кладовщик",
                        &[
                            RIGHT_GUID_READ,
                            RIGHT_GUID_VIEW,
                            RIGHT_GUID_INSERT,
                            RIGHT_GUID_UPDATE,
                            RIGHT_UNKNOWN_DELETE,
                            RIGHT_UNKNOWN_OTHER,
                        ],
                    ),
                    role_rights(
                        "r-admin",
                        "ПолныеПрава",
                        &[RIGHT_GUID_READ, RIGHT_UNKNOWN_OTHER],
                    ),
                ],
                ..Default::default()
            },
        );
        object_extras.insert(
            "Заказы".into(),
            ObjectExtras {
                rights: vec![
                    role_rights(
                        "r-orders",
                        "МенеджерЗаказов",
                        &[RIGHT_GUID_READ, RIGHT_GUID_INSERT, RIGHT_GUID_UPDATE],
                    ),
                    role_rights("r-observer", "Наблюдатель", &[RIGHT_GUID_VIEW]),
                    role_rights(
                        "r-admin",
                        "ПолныеПрава",
                        &[RIGHT_GUID_READ, RIGHT_GUID_INSERT],
                    ),
                ],
                ..Default::default()
            },
        );
        object_extras.insert(
            "ОтчетПродаж".into(),
            ObjectExtras {
                rights: vec![
                    role_rights("r-read", "ЧтениеСправочников", &[RIGHT_GUID_READ]),
                    role_rights(
                        "r-unknown",
                        "ТолькоНеизвестное",
                        &[RIGHT_UNKNOWN_DELETE, RIGHT_UNKNOWN_OTHER],
                    ),
                ],
                ..Default::default()
            },
        );
        Configuration {
            name: "Тестовая".into(),
            synonym: "Тестовая".into(),
            version: "1.0".into(),
            object_tables: Vec::new(),
            objects: vec![
                metadata_object("Номенклатура", ObjectKind::Catalog),
                metadata_object("Заказы", ObjectKind::Document),
                metadata_object("ОтчетПродаж", ObjectKind::Report),
            ],
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: vec![
                MetadataRef {
                    guid: "role-admin-sys".into(),
                    kind_code: 6,
                    name: "АдминистраторСистемы".into(),
                    synonym: "Администратор системы".into(),
                },
                MetadataRef {
                    guid: "role-empty".into(),
                    kind_code: 6,
                    name: "ПустаяРоль".into(),
                    synonym: "Пустая роль".into(),
                },
            ],
            object_extras,
            common_modules: Vec::new(),
            templates: Vec::new(),
        }
    }

    fn manager() -> RightsManager {
        let mut manager = RightsManager::new();

        let mut reader = Role::new("Чтение");
        reader.grant_object("Номенклатура", Right::Read);

        let mut editor = Role::new("Редактирование");
        editor.grant_object("Номенклатура", Right::Update);
        editor.grant_object("Заказы", Right::Read);
        editor.grant_object("Заказы", Right::Post);

        manager.add_role(reader).unwrap();
        manager.add_role(editor).unwrap();
        manager
            .add_user(
                User::new("Иванов")
                    .with_full_name("Иванов Иван")
                    .with_role("Чтение")
                    .with_role("Редактирование"),
            )
            .unwrap();
        manager
            .add_user(User::new("Петров").with_role("Чтение"))
            .unwrap();
        manager
    }

    #[test]
    fn rights_are_united_across_roles() {
        let manager = manager();
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Read));
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Update));
        assert!(manager.has_right("Иванов", "Заказы", Right::Post));
        assert!(!manager.has_right("Иванов", "Заказы", Right::Delete));
        assert_eq!(
            manager.effective_rights("Иванов", "Номенклатура"),
            BTreeSet::from([Right::Read, Right::Update])
        );
    }

    #[test]
    fn names_are_case_insensitive() {
        let manager = manager();
        assert!(manager.role("редактирование").is_some());
        assert!(manager.user("иВаНоВ").is_some());
        assert!(manager.has_right("иванов", "номенклатура", Right::Read));
    }

    #[test]
    fn unknown_and_disabled_users_have_no_rights() {
        let mut manager = manager();
        assert!(manager.effective_rights("Нет", "Номенклатура").is_empty());
        assert!(!manager.has_right("Петров", "Номенклатура", Right::Update));

        manager.user_mut("Петров").unwrap().disabled = true;
        assert!(manager
            .effective_rights("Петров", "Номенклатура")
            .is_empty());
        assert!(manager.global_rights("Петров").is_empty());
    }

    #[test]
    fn administration_grants_everything() {
        let mut manager = RightsManager::new();
        let mut admin = Role::new("Полные права");
        admin.grant(Right::Administration);
        manager.add_role(admin).unwrap();
        manager
            .add_user(User::new("Администратор").with_role("Полные права"))
            .unwrap();

        for right in Right::all() {
            assert!(manager.has_right("Администратор", "ЛюбойОбъект", right));
        }
        assert!(manager
            .global_rights("Администратор")
            .contains(&Right::Administration));
    }

    #[test]
    fn roles_can_be_granted_revoked_and_validated() {
        let mut manager = manager();
        let role = manager.role_mut("Чтение").unwrap();
        role.grant_object("Справочник", Right::Insert);
        assert!(role.has_object_right("Справочник", Right::Insert));
        assert!(role.revoke_object("Справочник", Right::Insert));
        assert!(!role.revoke_object("Справочник", Right::Insert));
        assert!(!role.has_object_right("Справочник", Right::Insert));

        assert_eq!(
            manager.add_role(Role::new("чтение")),
            Err(RightsError::DuplicateRole("чтение".into()))
        );
        assert_eq!(
            manager.add_role(Role::new("  ")),
            Err(RightsError::EmptyName("role"))
        );
        assert_eq!(
            manager.add_user(User::new("Сидоров").with_role("Нет такой")),
            Err(RightsError::UnknownRole("Нет такой".into()))
        );
        assert_eq!(
            manager.add_user(User::new("Иванов")),
            Err(RightsError::DuplicateUser("Иванов".into()))
        );

        assert!(manager.remove_user("Петров").is_some());
        assert!(manager.remove_user("Петров").is_none());
        assert!(manager.remove_role("Чтение").is_some());
        assert_eq!(manager.role_names(), vec!["Редактирование"]);
        assert_eq!(manager.user_names(), vec!["Иванов"]);
    }

    #[test]
    fn right_from_guid_maps_only_verified_guids() {
        assert_eq!(right_from_guid(RIGHT_GUID_READ), Some(Right::Read));
        assert_eq!(
            right_from_guid(&RIGHT_GUID_VIEW.to_ascii_uppercase()),
            Some(Right::Read)
        );
        assert_eq!(
            right_from_guid(&format!("  {}  ", RIGHT_GUID_INSERT)),
            Some(Right::Insert)
        );
        assert_eq!(right_from_guid(RIGHT_GUID_UPDATE), Some(Right::Update));
        // Unverified GUIDs are ignored instead of being mapped to Delete/Post.
        assert_eq!(right_from_guid(RIGHT_UNKNOWN_DELETE), None);
        assert_eq!(right_from_guid(RIGHT_UNKNOWN_OTHER), None);
        assert_eq!(right_from_guid(""), None);
    }

    #[test]
    fn from_configuration_builds_roles_and_object_rights() {
        let manager = RightsManager::from_configuration(&configuration_with_roles());
        // The configuration carries no users.
        assert!(manager.user_names().is_empty());

        let names: BTreeSet<&str> = manager.role_names().into_iter().collect();
        assert_eq!(
            names,
            BTreeSet::from([
                "АдминистраторСистемы",
                "Кладовщик",
                "МенеджерЗаказов",
                "Наблюдатель",
                "ПолныеПрава",
                "ПустаяРоль",
                "ТолькоНеизвестное",
                "ЧтениеСправочников",
            ])
        );

        // Role from object_extras: Read on a catalog and on a report.
        let reader = manager.role("чтениесправочников").unwrap();
        assert_eq!(
            reader.objects.get("Номенклатура"),
            Some(&BTreeSet::from([Right::Read]))
        );
        assert_eq!(
            reader.objects.get("ОтчетПродаж"),
            Some(&BTreeSet::from([Right::Read]))
        );
        assert!(!reader.has_object_right("Заказы", Right::Read));
        assert!(!reader.global.contains(&Right::Administration));

        // Read/View/Insert/Update are mapped; the unknown GUIDs add nothing.
        let storekeeper = manager.role("Кладовщик").unwrap();
        assert_eq!(
            storekeeper.objects.get("Номенклатура"),
            Some(&BTreeSet::from([
                Right::Read,
                Right::Insert,
                Right::Update
            ]))
        );
        assert!(!storekeeper.has_object_right("Номенклатура", Right::Delete));
        assert!(!storekeeper.has_object_right("Номенклатура", Right::Post));
        assert!(!storekeeper.has_object_right("Номенклатура", Right::Administration));
        assert!(!storekeeper.has_object_right("Заказы", Right::Read));

        let orders = manager.role("МенеджерЗаказов").unwrap();
        assert_eq!(
            orders.objects.get("Заказы"),
            Some(&BTreeSet::from([
                Right::Read,
                Right::Insert,
                Right::Update
            ]))
        );

        // «Просмотр» maps conservatively to Read.
        let observer = manager.role("Наблюдатель").unwrap();
        assert_eq!(
            observer.objects.get("Заказы"),
            Some(&BTreeSet::from([Right::Read]))
        );
        assert!(!observer.has_object_right("Заказы", Right::Insert));

        // A role with only unknown right GUIDs exists but gets no rights.
        let unknown = manager.role("ТолькоНеизвестное").unwrap();
        assert!(unknown.objects.is_empty());
        assert!(unknown.global.is_empty());
        for right in Right::all() {
            assert!(!unknown.has_object_right("ОтчетПродаж", right));
        }

        // A role descriptor without object rights creates an empty role.
        let empty = manager.role("ПустаяРоль").unwrap();
        assert!(empty.objects.is_empty());
        assert!(empty.global.is_empty());

        // Administrator roles get global Administration -> every right.
        for name in ["ПолныеПрава", "АдминистраторСистемы"] {
            let admin = manager.role(name).unwrap();
            assert!(admin.global.contains(&Right::Administration), "{name}");
            for right in Right::all() {
                assert!(
                    admin.has_object_right("ЛюбойОбъект", right),
                    "{name} {right}"
                );
            }
        }
    }

    #[test]
    fn administrator_role_names_are_recognized() {
        let mut object_extras = HashMap::new();
        object_extras.insert(
            "Товары".into(),
            ObjectExtras {
                rights: vec![
                    role_rights("r1", "полные права", &[RIGHT_GUID_READ]),
                    role_rights("r2", "АДМИНИСТРАТОР", &[RIGHT_GUID_READ]),
                    role_rights("r3", "Администратор_Системы", &[RIGHT_GUID_READ]),
                    role_rights("r4", "АдминистраторСклада", &[RIGHT_GUID_READ]),
                ],
                ..Default::default()
            },
        );
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            object_tables: Vec::new(),
            objects: vec![metadata_object("Товары", ObjectKind::Catalog)],
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras,
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let manager = RightsManager::from_configuration(&config);
        for name in ["полные права", "АДМИНИСТРАТОР", "Администратор_Системы"] {
            let role = manager.role(name).unwrap();
            assert!(role.global.contains(&Right::Administration), "{name}");
            for right in Right::all() {
                assert!(
                    role.has_object_right("ПроизвольныйОбъект", right),
                    "{name} {right}"
                );
            }
        }
        let warehouse = manager.role("АдминистраторСклада").unwrap();
        assert!(!warehouse.global.contains(&Right::Administration));
        assert_eq!(
            warehouse.objects.get("Товары"),
            Some(&BTreeSet::from([Right::Read]))
        );
        assert!(!warehouse.has_object_right("Товары", Right::Insert));
    }

    #[test]
    fn configuration_roles_can_be_assigned_to_users() {
        let mut manager = RightsManager::from_configuration(&configuration_with_roles());

        // Unknown user has no rights before any registration.
        assert!(manager
            .effective_rights("Неизвестный", "Номенклатура")
            .is_empty());
        assert!(!manager.has_right("Неизвестный", "Номенклатура", Right::Read));
        assert!(manager.global_rights("Неизвестный").is_empty());

        manager
            .add_user_with_roles("Иванов", ["ЧтениеСправочников", "Кладовщик"])
            .unwrap();
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Read));
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Insert));
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Update));
        assert!(!manager.has_right("Иванов", "Номенклатура", Right::Delete));
        assert!(!manager.has_right("Иванов", "Номенклатура", Right::Post));
        assert_eq!(
            manager.effective_rights("Иванов", "Номенклатура"),
            BTreeSet::from([Right::Read, Right::Insert, Right::Update])
        );
        assert!(manager.has_right("Иванов", "ОтчетПродаж", Right::Read));
        assert!(manager.effective_rights("Иванов", "Заказы").is_empty());
        assert!(!manager.global_rights("Иванов").contains(&Right::Administration));

        manager
            .add_user_with_roles("Администратор", ["ПолныеПрава"])
            .unwrap();
        for right in Right::all() {
            assert!(manager.has_right("Администратор", "ЛюбойОбъект", right));
        }
        assert_eq!(
            manager.global_rights("Администратор"),
            BTreeSet::from(Right::all())
        );

        // A user with only unknown GUID rights gets nothing.
        manager
            .add_user_with_roles("Петров", ["ТолькоНеизвестное"])
            .unwrap();
        for object in ["Номенклатура", "Заказы", "ОтчетПродаж"] {
            assert!(manager.effective_rights("Петров", object).is_empty());
        }
        assert!(manager.global_rights("Петров").is_empty());

        // Disabled users get nothing even with a real role.
        manager
            .add_user(User::new("Уволенный").with_role("Кладовщик").disabled())
            .unwrap();
        assert!(manager
            .effective_rights("Уволенный", "Номенклатура")
            .is_empty());

        // Validation errors are the same as for `add_user`.
        assert_eq!(
            manager.add_user_with_roles("Сидоров", ["Нет такой роли"]),
            Err(RightsError::UnknownRole("Нет такой роли".into()))
        );
        assert_eq!(
            manager.add_user_with_roles("Иванов", ["Кладовщик"]),
            Err(RightsError::DuplicateUser("Иванов".into()))
        );
    }

    #[test]
    fn from_configuration_with_users_registers_users_and_propagates_errors() {
        let config = configuration_with_roles();
        let manager = RightsManager::from_configuration_with_users(
            &config,
            [
                User::new("Иванов").with_role("Кладовщик"),
                User::new("Администратор").with_role("ПолныеПрава"),
            ],
        )
        .unwrap();
        assert_eq!(manager.user_names(), vec!["Администратор", "Иванов"]);
        assert!(manager.has_right("Иванов", "Номенклатура", Right::Update));
        assert!(manager.has_right("Администратор", "ОтчетПродаж", Right::Insert));
        assert!(manager.has_right(
            "Администратор",
            "ОтчетПродаж",
            Right::Administration
        ));

        let error = RightsManager::from_configuration_with_users(
            &config,
            [User::new("Плохой").with_role("Нет такой")],
        )
        .unwrap_err();
        assert_eq!(error, RightsError::UnknownRole("Нет такой".into()));
    }

    #[test]
    fn empty_configuration_builds_empty_manager() {
        let config = Configuration {
            name: "Пустая".into(),
            synonym: "Пустая".into(),
            version: "1.0".into(),
            object_tables: Vec::new(),
            objects: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: HashMap::new(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let manager = RightsManager::from_configuration(&config);
        assert!(manager.role_names().is_empty());
        assert!(manager.user_names().is_empty());
        assert!(manager.effective_rights("Кто угодно", "Что угодно").is_empty());
    }

    #[test]
    fn right_parse_accepts_english_and_russian_aliases() {
        assert_eq!(Right::parse("Read"), Some(Right::Read));
        assert_eq!(Right::parse("  insert "), Some(Right::Insert));
        assert_eq!(Right::parse("UPDATE"), Some(Right::Update));
        assert_eq!(Right::parse("delete"), Some(Right::Delete));
        assert_eq!(Right::parse("Post"), Some(Right::Post));
        assert_eq!(Right::parse("administration"), Some(Right::Administration));
        assert_eq!(Right::parse("Чтение"), Some(Right::Read));
        assert_eq!(Right::parse("добавление"), Some(Right::Insert));
        assert_eq!(Right::parse("Изменение"), Some(Right::Update));
        assert_eq!(Right::parse("Удаление"), Some(Right::Delete));
        assert_eq!(Right::parse("Проведение"), Some(Right::Post));
        assert_eq!(Right::parse("Администрирование"), Some(Right::Administration));
        assert_eq!(Right::parse("unknown"), None);
        assert_eq!(Right::parse(""), None);
        for right in Right::all() {
            assert_eq!(Right::parse(right.as_str()), Some(right));
        }
    }

    #[test]
    fn right_to_guid_maps_only_verified_rights() {
        assert_eq!(right_to_guid(Right::Read), Some(RIGHT_GUID_READ));
        assert_eq!(right_to_guid(Right::Insert), Some(RIGHT_GUID_INSERT));
        assert_eq!(right_to_guid(Right::Update), Some(RIGHT_GUID_UPDATE));
        assert_eq!(right_to_guid(Right::Delete), None);
        assert_eq!(right_to_guid(Right::Post), None);
        assert_eq!(right_to_guid(Right::Administration), None);
    }

    #[test]
    fn admin_role_names_are_public() {
        assert!(is_admin_role_name("ПолныеПрава"));
        assert!(is_admin_role_name("полные права"));
        assert!(is_admin_role_name("Администратор_Системы"));
        assert!(!is_admin_role_name("АдминистраторСклада"));
    }

    #[test]
    fn has_users_and_authenticate_check_enabled_canonical_user() {
        let mut manager = RightsManager::new();
        assert!(!manager.has_users());
        let mut role = Role::new("Чтение");
        role.grant_object("Номенклатура", Right::Read);
        manager.add_role(role).unwrap();
        manager
            .add_user(User::new("Иванов").with_role("Чтение"))
            .unwrap();
        manager
            .add_user(User::new("Уволенный").with_role("Чтение").disabled())
            .unwrap();
        assert!(manager.has_users());

        let canonical = manager.authenticate("иВаНоВ").expect("enabled user");
        assert_eq!(canonical.name, "Иванов");
        assert!(manager.authenticate("нет такого").is_none());
        assert!(manager.authenticate("Уволенный").is_none());
        assert!(manager.authenticate("").is_none());
    }
}
