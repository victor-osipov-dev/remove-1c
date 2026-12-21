//! Configurator project: an editable configuration model plus the file it was
//! loaded from, a dirty flag, and the recent-projects list.
//!
//! # Project files
//!
//! A project is stored with the designer text format of
//! [`ConfigModel::save_to_str`]/[`ConfigModel::load_from_str`] (see
//! [`super::model`]). The project file *is* the configuration text file, so it
//! can also be inspected or edited by hand.
//!
//! Loading never writes: [`Project::open`] and [`Project::load_into`] read and
//! parse the file first and only replace the in-memory model on success, so a
//! broken file cannot destroy the project (or itself).
//!
//! # Recent projects
//!
//! [`RecentProjects`] keeps the last [`MAX_RECENT_PROJECTS`] opened/saved
//! project paths, newest first, without duplicates, dropping entries whose file
//! no longer exists. It is persisted as one path per line in a small text file
//! (`%APPDATA%\remove-1c\recent-projects.txt` by default, see
//! [`default_recent_path`]).

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::model::ConfigModel;

/// Maximum number of entries kept in the recent-projects list.
pub const MAX_RECENT_PROJECTS: usize = 10;

/// Name of the file used by [`default_recent_path`].
pub const RECENT_FILE_NAME: &str = "recent-projects.txt";

// ---------------------------------------------------------------------------
// Project
// ---------------------------------------------------------------------------

/// Errors of the project file operations.
#[derive(Debug)]
pub enum ProjectError {
    /// [`Project::save`] was called on a project that has no file yet.
    NoPath,
    /// The file could not be read or written.
    Io { path: PathBuf, source: io::Error },
    /// The file was read but is not a valid configuration file.
    Parse { path: PathBuf, message: String },
}

impl fmt::Display for ProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProjectError::NoPath => write!(
                f,
                "project has no file yet: use «Сохранить как...» first"
            ),
            ProjectError::Io { path, source } => {
                write!(f, "{}: {}", path.display(), source)
            }
            ProjectError::Parse { path, message } => {
                write!(f, "{}: {}", path.display(), message)
            }
        }
    }
}

impl std::error::Error for ProjectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ProjectError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// An open configuration project: the editable model, the file it belongs to
/// (`None` until the first save) and whether it has unsaved changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub path: Option<PathBuf>,
    pub model: ConfigModel,
    pub dirty: bool,
}

impl Project {
    /// New unsaved project over `model` (no file, not dirty).
    pub fn new(model: ConfigModel) -> Project {
        Project {
            path: None,
            model,
            dirty: false,
        }
    }

    /// Load a project file into a new project. The file is only read.
    pub fn open(path: impl AsRef<Path>) -> Result<Project, ProjectError> {
        let path = path.as_ref();
        let model = read_model(path)?;
        Ok(Project {
            path: Some(path.to_path_buf()),
            model,
            dirty: false,
        })
    }

    /// Load a project file into this project.
    ///
    /// The file is read and parsed before anything is changed, so on error the
    /// project keeps its previous path and model.
    pub fn load_into(&mut self, path: impl AsRef<Path>) -> Result<(), ProjectError> {
        let path = path.as_ref();
        let model = read_model(path)?;
        self.path = Some(path.to_path_buf());
        self.model = model;
        self.dirty = false;
        Ok(())
    }

    /// Save to the current file. Fails with [`ProjectError::NoPath`] when the
    /// project has no file yet (use [`Project::save_as`]).
    pub fn save(&mut self) -> Result<(), ProjectError> {
        let path = self.path.clone().ok_or(ProjectError::NoPath)?;
        self.write(path)
    }

    /// Save to `path` and remember it as the project file.
    ///
    /// On error the path and dirty flag are left unchanged.
    pub fn save_as(&mut self, path: impl AsRef<Path>) -> Result<(), ProjectError> {
        self.write(path.as_ref().to_path_buf())
    }

    fn write(&mut self, path: PathBuf) -> Result<(), ProjectError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|source| ProjectError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
        }
        self.model
            .save_to_file(&path)
            .map_err(|source| ProjectError::Io {
                path: path.clone(),
                source,
            })?;
        self.path = Some(path);
        self.dirty = false;
        Ok(())
    }

    /// Mark the project as changed since the last save.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Short name shown in the caption: the configuration name, falling back to
    /// the project file stem, then to a placeholder.
    pub fn name(&self) -> String {
        let name = self.model.name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
        if let Some(stem) = self.path.as_deref().and_then(Path::file_stem) {
            let stem = stem.to_string_lossy();
            if !stem.is_empty() {
                return stem.into_owned();
            }
        }
        "Безымянный".to_string()
    }

    /// Loads `*.fext` form extensions stored next to the project file (sorted
    /// by path). A project without a file, or a directory without `.fext`
    /// files, yields an empty list.
    pub fn load_form_extensions(
        &self,
    ) -> Result<Vec<crate::forms::managed::FormExtension>, ProjectError> {
        let Some(dir) = self.path.as_deref().and_then(Path::parent) else {
            return Ok(Vec::new());
        };
        if dir.as_os_str().is_empty() || !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut files = Vec::new();
        for entry in fs::read_dir(dir).map_err(|source| ProjectError::Io {
            path: dir.to_path_buf(),
            source,
        })? {
            let entry = entry.map_err(|source| ProjectError::Io {
                path: dir.to_path_buf(),
                source,
            })?;
            let file = entry.path();
            if file.is_file()
                && file
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("fext"))
                    .unwrap_or(false)
            {
                files.push(file);
            }
        }
        files.sort();
        let mut extensions = Vec::with_capacity(files.len());
        for file in files {
            let extension = crate::forms::managed::FormExtension::load_from_file(&file)
                .map_err(|e| ProjectError::Parse {
                    path: file,
                    message: e.to_string(),
                })?;
            extensions.push(extension);
        }
        Ok(extensions)
    }

    /// Caption of the project: [`Project::name`] plus ` *` while dirty.
    pub fn title(&self) -> String {
        if self.dirty {
            format!("{} *", self.name())
        } else {
            self.name()
        }
    }
}

/// Read and parse a project file without touching any project state.
fn read_model(path: &Path) -> Result<ConfigModel, ProjectError> {
    let text = fs::read_to_string(path).map_err(|source| ProjectError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    // Tolerate a UTF-8 BOM (Windows editors often add one).
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    ConfigModel::load_from_str(text).map_err(|message| ProjectError::Parse {
        path: path.to_path_buf(),
        message,
    })
}

// ---------------------------------------------------------------------------
// Recent projects
// ---------------------------------------------------------------------------

/// Most recently used project files, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecentProjects {
    paths: Vec<PathBuf>,
}

impl RecentProjects {
    pub fn new() -> RecentProjects {
        RecentProjects::default()
    }

    pub fn items(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    /// Add `path` as the newest entry, then drop duplicates, missing files and
    /// anything past [`MAX_RECENT_PROJECTS`].
    ///
    /// A path whose file does not exist is dropped as well (the entry is only
    /// useful when it can be opened).
    pub fn add_prune(&mut self, path: impl Into<PathBuf>) {
        let path = path.into();
        let mut next = Vec::with_capacity(self.paths.len() + 1);
        next.push(path);
        for old in self.paths.drain(..) {
            if !same_path(&old, &next[0]) && old.exists() {
                next.push(old);
            }
        }
        next.retain(|p| p.exists());
        next.truncate(MAX_RECENT_PROJECTS);
        self.paths = next;
    }

    /// Drop entries whose file no longer exists.
    pub fn prune_missing(&mut self) {
        self.paths.retain(|p| p.exists());
    }

    /// Remove one entry (for example a project the user deleted).
    pub fn remove(&mut self, path: impl AsRef<Path>) {
        let path = path.as_ref();
        self.paths.retain(|p| !same_path(p, path));
    }

    /// Load the list from a text file (one path per line).
    ///
    /// A missing or unreadable file yields an empty list; missing project files
    /// are pruned. `#` lines and blank lines are ignored.
    pub fn load(path: impl AsRef<Path>) -> RecentProjects {
        let Ok(text) = fs::read_to_string(path) else {
            return RecentProjects::new();
        };
        // Tolerate a UTF-8 BOM before the first path.
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let mut recent = RecentProjects {
            paths: text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .map(PathBuf::from)
                .collect(),
        };
        recent.paths.truncate(MAX_RECENT_PROJECTS);
        recent.prune_missing();
        recent
    }

    /// Persist the list, creating the parent directory when needed.
    pub fn save(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut text = String::from("# remove1c recent projects (newest first)\n");
        for item in &self.paths {
            text.push_str(&item.to_string_lossy());
            text.push('\n');
        }
        fs::write(path, text)
    }
}

/// Default location of the recent-projects file:
/// `%APPDATA%\remove-1c\recent-projects.txt` on Windows (falls back to the home
/// directory elsewhere). `None` only when no base directory is known.
pub fn default_recent_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))?;
    Some(base.join("remove-1c").join(RECENT_FILE_NAME))
}

/// Windows paths are case-insensitive; compare them lowercased there.
fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::designer::model::{AttrDef, ObjectRef, TabularDef, TypeDef};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

    /// Self-cleaning temporary directory (no external crates).
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let n = NEXT_TEMP.fetch_add(1, Ordering::SeqCst);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "remove1c-project-{}-{}-{}",
                std::process::id(),
                n,
                nanos
            ));
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        /// Create an existing (empty) file so recent-list pruning keeps it.
        fn touch(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, b"").unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_model() -> ConfigModel {
        let mut model = ConfigModel::new("Учёт", "Учёт");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Наименование", "Наименование", TypeDef::String),
            )
            .unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        model.set_document_posting("Заказы", true).unwrap();
        model
            .add_tabular_section(
                &ObjectRef::document("Заказы"),
                TabularDef::new("Товары", "Товары"),
            )
            .unwrap();
        model
    }

    #[test]
    fn new_project_is_clean_without_path() {
        let project = Project::new(sample_model());
        assert!(project.path.is_none());
        assert!(!project.is_dirty());
        assert_eq!(project.title(), "Учёт");
    }

    #[test]
    fn title_marks_dirty() {
        let mut project = Project::new(ConfigModel::new("Моя конфигурация", ""));
        assert_eq!(project.title(), "Моя конфигурация");
        project.mark_dirty();
        assert!(project.is_dirty());
        assert_eq!(project.title(), "Моя конфигурация *");
    }

    #[test]
    fn title_falls_back_to_file_stem_and_placeholder() {
        let mut project = Project::new(ConfigModel::default());
        assert_eq!(project.title(), "Безымянный");
        project.path = Some(PathBuf::from("dir").join("склад.txt"));
        assert_eq!(project.title(), "склад");
    }

    #[test]
    fn save_without_path_is_an_error() {
        let mut project = Project::new(sample_model());
        project.mark_dirty();
        assert!(matches!(project.save(), Err(ProjectError::NoPath)));
        // Nothing changed on failure.
        assert!(project.path.is_none());
        assert!(project.is_dirty());
    }

    #[test]
    fn save_as_then_open_round_trip() {
        let dir = TempDir::new();
        let file = dir.path().join("project.txt");
        let mut project = Project::new(sample_model());
        project.mark_dirty();
        project.save_as(&file).unwrap();
        assert_eq!(project.path.as_deref(), Some(file.as_path()));
        assert!(!project.is_dirty());

        let reopened = Project::open(&file).unwrap();
        assert_eq!(reopened.model, project.model);
        assert_eq!(reopened.path.as_deref(), Some(file.as_path()));
        assert!(!reopened.is_dirty());
    }

    #[test]
    fn save_clears_dirty_and_reuses_path() {
        let dir = TempDir::new();
        let file = dir.path().join("p.txt");
        let mut project = Project::new(sample_model());
        project.save_as(&file).unwrap();
        project.model.add_catalog("Новый", "").unwrap();
        project.mark_dirty();
        assert_eq!(project.title(), "Учёт *");
        project.save().unwrap();
        assert!(!project.is_dirty());
        assert_eq!(project.title(), "Учёт");
        let reopened = Project::open(&file).unwrap();
        assert!(reopened.model.catalog("Новый").is_some());
    }

    #[test]
    fn save_as_creates_missing_parent_directories() {
        let dir = TempDir::new();
        let file = dir.path().join("a").join("b").join("project.txt");
        let mut project = Project::new(sample_model());
        project.save_as(&file).unwrap();
        assert!(file.is_file());
    }

    #[test]
    fn failed_load_keeps_the_project() {
        let dir = TempDir::new();
        let good = dir.path().join("good.txt");
        let mut project = Project::new(sample_model());
        project.save_as(&good).unwrap();
        let before = project.clone();

        let bad = dir.path().join("bad.txt");
        fs::write(&bad, "not a configuration\n").unwrap();
        let err = project.load_into(&bad).unwrap_err();
        assert!(matches!(err, ProjectError::Parse { .. }));
        assert_eq!(project, before);

        // The invalid file is untouched (load never writes).
        assert_eq!(fs::read_to_string(&bad).unwrap(), "not a configuration\n");
    }

    #[test]
    fn project_loads_sibling_fext_form_extensions() {
        let dir = TempDir::new();
        let model = sample_model();
        let project_path = dir.path().join("configuration.txt");
        let project = Project {
            path: Some(project_path.clone()),
            model: model.clone(),
            dirty: false,
        };
        assert!(project.load_form_extensions().unwrap().is_empty());

        crate::forms::managed::FormExtension::new("B", "Заказы")
            .with_title("Заказы (расш.)")
            .save_to_file(dir.path().join("02_b.fext"))
            .unwrap();
        crate::forms::managed::FormExtension::new("A", "Номенклатура")
            .hide_element("Артикул")
            .save_to_file(dir.path().join("01_a.fext"))
            .unwrap();
        let loaded = project.load_form_extensions().expect("load fext");
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].name, "A");
        assert_eq!(loaded[1].name, "B");
        assert_eq!(loaded[1].title.as_deref(), Some("Заказы (расш.)"));

        let no_path = Project::new(model);
        assert!(no_path.load_form_extensions().unwrap().is_empty());
    }

    #[test]
    fn project_reports_malformed_fext_file() {
        let dir = TempDir::new();
        fs::write(dir.path().join("broken.fext"), "{2}").unwrap();
        let project = Project {
            path: Some(dir.path().join("configuration.txt")),
            model: sample_model(),
            dirty: false,
        };
        assert!(matches!(
            project.load_form_extensions(),
            Err(ProjectError::Parse { .. })
        ));
    }

    #[test]
    fn open_missing_file_reports_io_error() {
        let dir = TempDir::new();
        let err = Project::open(dir.path().join("missing.txt")).unwrap_err();
        assert!(matches!(err, ProjectError::Io { .. }));
        assert!(err.to_string().contains("missing.txt"));
    }

    #[test]
    fn recent_add_prune_dedupes_and_orders_newest_first() {
        let dir = TempDir::new();
        let a = dir.touch("a.txt");
        let b = dir.touch("b.txt");
        let c = dir.touch("c.txt");
        let mut recent = RecentProjects::new();
        recent.add_prune(&a);
        recent.add_prune(&b);
        recent.add_prune(&c);
        assert_eq!(recent.items(), [c.clone(), b.clone(), a.clone()]);
        // Re-adding moves to the front instead of duplicating.
        recent.add_prune(&a);
        assert_eq!(recent.items(), [a.clone(), c.clone(), b.clone()]);
        assert_eq!(recent.len(), 3);
    }

    #[test]
    fn recent_skips_missing_files() {
        let dir = TempDir::new();
        let alive = dir.touch("alive.txt");
        let gone = dir.touch("gone.txt");
        let mut recent = RecentProjects::new();
        recent.add_prune(&gone);
        recent.add_prune(&alive);
        fs::remove_file(&gone).unwrap();
        // Adding something else prunes the vanished entry.
        recent.add_prune(&dir.touch("other.txt"));
        assert!(!recent.items().iter().any(|p| p == &gone));
        assert!(recent.items().iter().any(|p| p == &alive));
        // A path that does not exist is not added at all.
        recent.add_prune(dir.path().join("never.txt"));
        assert!(!recent
            .items()
            .iter()
            .any(|p| p.ends_with("never.txt")));
    }

    #[test]
    fn recent_caps_at_max() {
        let dir = TempDir::new();
        let mut recent = RecentProjects::new();
        let mut paths = Vec::new();
        for i in 0..(MAX_RECENT_PROJECTS + 3) {
            let path = dir.touch(&format!("p{}.txt", i));
            recent.add_prune(&path);
            paths.push(path);
        }
        assert_eq!(recent.len(), MAX_RECENT_PROJECTS);
        // Newest first: the last 10 added survive.
        let expected: Vec<PathBuf> = paths.iter().rev().take(MAX_RECENT_PROJECTS).cloned().collect();
        assert_eq!(recent.items(), expected.as_slice());
    }

    #[test]
    fn recent_persists_to_a_text_file() {
        let dir = TempDir::new();
        let a = dir.touch("a.txt");
        let b = dir.touch("b.txt");
        let mut recent = RecentProjects::new();
        recent.add_prune(&a);
        recent.add_prune(&b);
        let store = dir.path().join("cfg").join("recent.txt");
        recent.save(&store).unwrap();
        let loaded = RecentProjects::load(&store);
        assert_eq!(loaded, recent);
        assert_eq!(loaded.items(), [b, a]);
    }

    #[test]
    fn utf8_bom_is_tolerated_in_project_and_recent_files() {
        let dir = TempDir::new();
        let project_file = dir.path().join("bom.txt");
        let mut project = Project::new(sample_model());
        project.save_as(&project_file).unwrap();
        let body = fs::read(&project_file).unwrap();
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(&body);
        fs::write(&project_file, with_bom).unwrap();
        let reopened = Project::open(&project_file).unwrap();
        assert_eq!(reopened.model, project.model);

        let recent_file = dir.path().join("recent.txt");
        fs::write(
            &recent_file,
            format!("\u{feff}{}\n", project_file.display()),
        )
        .unwrap();
        let recent = RecentProjects::load(&recent_file);
        assert_eq!(recent.items(), [project_file]);
    }

    #[test]
    fn recent_load_missing_file_is_empty_and_prunes_missing_entries() {
        let dir = TempDir::new();
        assert!(RecentProjects::load(dir.path().join("nope.txt")).is_empty());

        let kept = dir.touch("kept.txt");
        let store = dir.path().join("recent.txt");
        fs::write(
            &store,
            format!(
                "# comment\n\n{}\n{}\n",
                kept.display(),
                dir.path().join("gone.txt").display()
            ),
        )
        .unwrap();
        let loaded = RecentProjects::load(&store);
        assert_eq!(loaded.items(), [kept]);
    }
}
