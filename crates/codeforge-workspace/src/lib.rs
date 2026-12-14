//! Workspace discovery, language detection, file hashing, and lightweight indexing.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::SystemTime;

use codeforge_protocol::{Language, LanguageStats, Result, WorkspaceSummary};
use ignore::WalkBuilder;
use sha2::{Digest, Sha256};

pub mod artifact;

pub use artifact::{WorkspaceLock, WrittenArtifact};

const DEFAULT_MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const PROJECT_MARKERS: &[&str] = &[
    "pyproject.toml",
    "requirements.txt",
    "Cargo.toml",
    "CMakeLists.txt",
    "Makefile",
    "package.json",
    "tsconfig.json",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "go.mod",
    "pubspec.yaml",
    "fleet.toml",
    ".codeforge.toml",
];

#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    #[error("workspace path does not exist: {0}")]
    Missing(PathBuf),
    #[error("workspace path is not a directory: {0}")]
    NotDirectory(PathBuf),
    #[error("cannot read workspace: {0}")]
    Io(#[from] std::io::Error),
    #[error("workspace file exceeds configured limit of {limit} bytes: {path}")]
    FileTooLarge { path: PathBuf, limit: u64 },
    #[error("path escapes the workspace: {0}")]
    OutsideWorkspace(PathBuf),
    #[error("path uses a Windows reserved device name ({name}): {path:?}")]
    ReservedDeviceName { name: String, path: PathBuf },
    #[error("workspace is busy, another operation holds the lock: {0}")]
    WorkspaceBusy(PathBuf),
    #[error("write target exists but is not a regular file: {0}")]
    NotRegularFile(PathBuf),
    #[error("write did not round-trip, the temporary file was discarded: {0}")]
    ArtifactCorrupted(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    pub path: PathBuf,
    pub relative_path: PathBuf,
    pub language: Option<Language>,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub hash: String,
}

#[derive(Debug)]
pub struct WorkspaceManager {
    root: PathBuf,
    project_markers: Vec<String>,
    records: RwLock<HashMap<PathBuf, FileRecord>>,
    max_file_bytes: u64,
}

impl WorkspaceManager {
    pub fn open(root: impl AsRef<Path>) -> std::result::Result<Self, WorkspaceError> {
        let root = root.as_ref();
        if !root.exists() {
            return Err(WorkspaceError::Missing(root.to_path_buf()));
        }
        if !root.is_dir() {
            return Err(WorkspaceError::NotDirectory(root.to_path_buf()));
        }
        let root = root.canonicalize()?;
        let project_markers = discover_project_markers(&root);
        let manager = Self {
            root,
            project_markers,
            records: RwLock::new(HashMap::new()),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        };
        manager.scan()?;
        Ok(manager)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn records(&self) -> Vec<FileRecord> {
        self.records
            .read()
            .map(|records| records.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn files_for_language(&self, language: Language) -> Vec<PathBuf> {
        let mut files = self
            .records()
            .into_iter()
            .filter(|record| record.language == Some(language))
            .map(|record| record.path)
            .collect::<Vec<_>>();
        files.sort();
        files
    }

    pub fn language_stats(&self) -> BTreeMap<Language, LanguageStats> {
        let mut stats = BTreeMap::<Language, LanguageStats>::new();
        for record in self.records() {
            if let Some(language) = record.language {
                let entry = stats.entry(language).or_default();
                entry.files += 1;
                entry.bytes += record.size;
            }
        }
        stats
    }

    pub fn summary(&self) -> WorkspaceSummary {
        let root = self.root.clone();
        WorkspaceSummary {
            name: root
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("workspace")
                .to_owned(),
            languages: self.language_stats(),
            project_markers: self.project_markers.clone(),
            git_repository: self.root.join(".git").exists(),
            git_branch: None,
            root,
        }
    }

    pub fn scan(&self) -> std::result::Result<Vec<FileRecord>, WorkspaceError> {
        let mut builder = WalkBuilder::new(&self.root);
        builder
            .hidden(false)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .ignore(true)
            .parents(true)
            .follow_links(false)
            .filter_entry(|entry| {
                let name = entry.file_name().to_string_lossy();
                !matches!(
                    name.as_ref(),
                    ".git" | ".codeforge" | "target" | "node_modules" | "dist" | "build"
                )
            });

        let mut records = HashMap::new();
        for entry in builder.build() {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    tracing::warn!(%error, root = %self.root.display(), "skipping unreadable workspace entry");
                    continue;
                }
            };
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                continue;
            }
            let path = entry.path();
            let relative_path = self.relative(path);
            let language = path
                .extension()
                .and_then(|ext| ext.to_str())
                .and_then(Language::from_extension);
            if language.is_none() && !is_known_project_marker(path) {
                continue;
            }
            match self.file_record(path, relative_path, language) {
                Ok(record) => {
                    records.insert(record.path.clone(), record);
                }
                Err(WorkspaceError::FileTooLarge { .. }) => {
                    tracing::debug!(path = %path.display(), "skipping large workspace file");
                }
                Err(error) => return Err(error),
            }
        }

        if let Ok(mut cache) = self.records.write() {
            *cache = records.clone();
        }
        let mut values = records.drain().map(|(_, value)| value).collect::<Vec<_>>();
        values.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
        Ok(values)
    }

    pub fn refresh_file(&self, path: impl AsRef<Path>) -> Result<FileRecord, WorkspaceError> {
        let absolute = self.resolve_checked(path)?;
        let relative = self.relative(&absolute);
        let language = absolute
            .extension()
            .and_then(|ext| ext.to_str())
            .and_then(Language::from_extension);
        let record = self.file_record(&absolute, relative, language)?;
        if let Ok(mut cache) = self.records.write() {
            cache.insert(absolute, record.clone());
        }
        Ok(record)
    }

    pub fn read_text(&self, path: impl AsRef<Path>) -> std::result::Result<String, WorkspaceError> {
        let path = self.resolve_checked(path)?;
        let metadata = fs::metadata(&path)?;
        if metadata.len() > self.max_file_bytes {
            return Err(WorkspaceError::FileTooLarge {
                path,
                limit: self.max_file_bytes,
            });
        }
        Ok(fs::read_to_string(path)?)
    }

    pub fn resolve_checked(
        &self,
        path: impl AsRef<Path>,
    ) -> std::result::Result<PathBuf, WorkspaceError> {
        let path = path.as_ref();
        enforce_reserved_names(path)?;
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        };
        let canonical = candidate
            .canonicalize()
            .map_err(|_| WorkspaceError::OutsideWorkspace(candidate.clone()))?;
        if strip_prefix_components(&self.root, &canonical).is_none() {
            return Err(WorkspaceError::OutsideWorkspace(candidate));
        }
        Ok(canonical)
    }

    pub fn relative(&self, path: impl AsRef<Path>) -> PathBuf {
        let path = path.as_ref();
        strip_prefix_components(&self.root, path).unwrap_or_else(|| path.to_path_buf())
    }

    pub fn set_max_file_bytes(&mut self, limit: u64) {
        self.max_file_bytes = limit.max(1);
    }

    fn file_record(
        &self,
        path: &Path,
        relative_path: PathBuf,
        language: Option<Language>,
    ) -> std::result::Result<FileRecord, WorkspaceError> {
        let metadata = fs::metadata(path)?;
        if metadata.len() > self.max_file_bytes {
            return Err(WorkspaceError::FileTooLarge {
                path: path.to_path_buf(),
                limit: self.max_file_bytes,
            });
        }
        let bytes = fs::read(path)?;
        Ok(FileRecord {
            path: path.to_path_buf(),
            relative_path,
            language,
            size: metadata.len(),
            modified: metadata.modified().ok(),
            hash: hash_bytes(&bytes),
        })
    }
}

pub fn hash_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn hash_file(path: impl AsRef<Path>) -> std::io::Result<String> {
    Ok(hash_bytes(&fs::read(path)?))
}

fn component_eq(left: &std::ffi::OsStr, right: &std::ffi::OsStr) -> bool {
    #[cfg(windows)]
    {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

/// Strips `root` from `path` component-wise. On Windows the comparison is
/// case-insensitive so that a case-only mismatch cannot bypass the boundary.
fn strip_prefix_components(root: &Path, path: &Path) -> Option<PathBuf> {
    let mut path_components = path.components();
    for root_comp in root.components() {
        let path_comp = path_components.next()?;
        if !component_eq(root_comp.as_os_str(), path_comp.as_os_str()) {
            return None;
        }
    }
    Some(path_components.as_path().to_path_buf())
}

/// Rejects a path that uses a Windows reserved device name, but only where it is
/// actually dangerous. On Windows such a name resolves to a device, so the write
/// must be blocked; on Unix the same names are ordinary files, so the check is a
/// no-op there. The shared detector still runs on non-Windows builds (result
/// discarded) so the platform-independent rule stays compiled and exercised on
/// every host instead of only on the Windows CI runner.
fn enforce_reserved_names(path: &Path) -> std::result::Result<(), WorkspaceError> {
    #[cfg(windows)]
    {
        if let Some(name) = codeforge_protocol::path::windows_reserved_device_name(path) {
            return Err(WorkspaceError::ReservedDeviceName {
                name,
                path: path.to_path_buf(),
            });
        }
    }
    #[cfg(not(windows))]
    {
        let _ = codeforge_protocol::path::windows_reserved_device_name(path);
    }
    Ok(())
}

pub fn detect_languages(root: impl AsRef<Path>) -> std::io::Result<Vec<Language>> {
    let root = root.as_ref();
    let mut languages = HashSet::new();
    if root.join("pyproject.toml").exists() || root.join("requirements.txt").exists() {
        languages.insert(Language::Python);
    }
    if root.join("Cargo.toml").exists() {
        languages.insert(Language::Rust);
    }
    if root.join("CMakeLists.txt").exists() || root.join("Makefile").exists() {
        languages.insert(Language::C);
    }
    if root.join("package.json").exists() || root.join("tsconfig.json").exists() {
        languages.insert(Language::JavaScript);
        if root.join("tsconfig.json").exists() {
            languages.insert(Language::TypeScript);
        }
    }
    if root.join("pom.xml").exists()
        || root.join("build.gradle").exists()
        || root.join("build.gradle.kts").exists()
    {
        languages.insert(Language::Java);
    }
    if root.join("go.mod").exists() {
        languages.insert(Language::Go);
    }
    if root.join("pubspec.yaml").exists() {
        languages.insert(Language::Dart);
    }
    let manager =
        WorkspaceManager::open(root).map_err(|error| std::io::Error::other(error.to_string()))?;
    for record in manager.records() {
        if let Some(language) = record.language {
            languages.insert(language);
        }
    }
    let mut ordered = languages.into_iter().collect::<Vec<_>>();
    ordered.sort_by_key(|language| language.as_str());
    Ok(ordered)
}

fn discover_project_markers(root: &Path) -> Vec<String> {
    PROJECT_MARKERS
        .iter()
        .filter(|marker| root.join(marker).exists())
        .map(|marker| (*marker).to_owned())
        .collect()
}

fn is_known_project_marker(path: &Path) -> bool {
    path.file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|name| PROJECT_MARKERS.contains(&name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};

    #[test]
    fn indexes_supported_source_files_and_detects_project() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("Cargo.toml"), "[package]\nname='x'\n").expect("manifest");
        fs::write(temp.path().join("src.rs"), "fn main() {}\n").expect("source");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        assert_eq!(manager.files_for_language(Language::Rust).len(), 1);
        assert!(
            manager
                .summary()
                .project_markers
                .contains(&"Cargo.toml".to_owned())
        );
    }

    #[test]
    fn hash_is_stable() {
        assert_eq!(
            hash_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(hash_bytes(b"forge"), hash_bytes(b"forge"));
        assert_ne!(hash_bytes(b"forge"), hash_bytes(b"forge2"));
    }

    #[test]
    fn rejects_escape_through_parent_dirs() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("workspace");
        fs::create_dir_all(&root).expect("root");
        fs::write(root.join("inside.txt"), "inside").expect("write");
        fs::write(temp.path().join("outside.txt"), "outside").expect("write");
        let manager = WorkspaceManager::open(&root).expect("workspace");
        let error = manager
            .resolve_checked(Path::new("../outside.txt"))
            .expect_err("parent-dir escape must be rejected");
        assert!(matches!(error, WorkspaceError::OutsideWorkspace(_)));
    }

    #[test]
    fn rejects_absolute_path_outside_workspace() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("workspace");
        fs::create_dir_all(&root).expect("root");
        fs::write(temp.path().join("outside.txt"), "outside").expect("write");
        let manager = WorkspaceManager::open(&root).expect("workspace");
        let error = manager
            .resolve_checked(temp.path().join("outside.txt"))
            .expect_err("absolute path outside the workspace must be rejected");
        assert!(matches!(error, WorkspaceError::OutsideWorkspace(_)));
    }

    #[test]
    fn resolves_plain_relative_path_inside_workspace() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("inside.txt"), "inside").expect("write");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        let resolved = manager
            .resolve_checked(Path::new("inside.txt"))
            .expect("resolve");
        assert_eq!(
            resolved,
            temp.path()
                .canonicalize()
                .expect("canon")
                .join("inside.txt")
        );
        assert_eq!(manager.read_text("inside.txt").expect("read"), "inside");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape_from_workspace() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("workspace");
        fs::create_dir_all(&root).expect("root");
        fs::write(temp.path().join("secret.txt"), "secret").expect("secret");
        symlink(temp.path().join("secret.txt"), root.join("link.txt")).expect("symlink");
        let manager = WorkspaceManager::open(&root).expect("workspace");
        let error = manager
            .resolve_checked(Path::new("link.txt"))
            .expect_err("final-component symlink escape must be rejected");
        assert!(matches!(error, WorkspaceError::OutsideWorkspace(_)));
    }

    #[test]
    fn write_artifact_creates_new_files_and_is_idempotent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        let relative = Path::new(".codeforge/evidence/bundle.json");
        let first = manager
            .write_artifact(relative, b"{\"a\":1}")
            .expect("first write");
        assert!(first.written);
        assert_eq!(first.bytes, 7);
        assert_eq!(first.hash, hash_bytes(b"{\"a\":1}"));
        assert_eq!(
            fs::read(&first.path).expect("read"),
            b"{\"a\":1}",
            "the hash must describe bytes on disk, not the supplied buffer"
        );
        assert_eq!(
            first.relative_path,
            PathBuf::from(".codeforge/evidence/bundle.json")
        );

        let again = manager
            .write_artifact(relative, b"{\"a\":1}")
            .expect("repeat");
        assert!(!again.written, "identical content must not be rewritten");
        assert_eq!(again.hash, first.hash);

        let replaced = manager
            .write_artifact(relative, b"{\"a\":2}")
            .expect("changed content");
        assert!(replaced.written);
        assert_eq!(fs::read(&replaced.path).expect("read"), b"{\"a\":2}");
    }

    #[test]
    fn write_artifact_rejects_lexical_escapes_and_leaves_nothing_behind() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        for rejected in [
            Path::new("../outside.txt"),
            Path::new(".codeforge/../../outside.txt"),
            Path::new(".."),
        ] {
            let error = manager
                .write_artifact(rejected, b"x")
                .expect_err("lexical escape must be rejected");
            assert!(
                matches!(error, WorkspaceError::OutsideWorkspace(_)),
                "{rejected:?} produced {error:?}"
            );
        }
        assert!(
            !temp.path().join("outside.txt").exists(),
            "a rejected write must not create anything outside the workspace"
        );
    }

    #[test]
    fn write_artifact_rejects_an_absolute_target() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        let absolute = if cfg!(windows) {
            PathBuf::from(r"E:\codeforge-artifact-outside.txt")
        } else {
            PathBuf::from("/codeforge-artifact-outside.txt")
        };
        let error = manager
            .write_artifact(&absolute, b"x")
            .expect_err("an absolute target is not a workspace-relative artifact");
        assert!(matches!(error, WorkspaceError::OutsideWorkspace(_)));
    }

    #[cfg(windows)]
    #[test]
    fn write_artifact_rejects_reserved_device_name() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        let error = manager
            .write_artifact(Path::new("CON.txt"), b"x")
            .expect_err("reserved device name must be rejected on Windows");
        assert!(matches!(error, WorkspaceError::ReservedDeviceName { .. }));
    }

    #[test]
    fn write_artifact_rejects_a_directory_target() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        fs::create_dir_all(temp.path().join("slot")).expect("directory");
        let error = manager
            .write_artifact(Path::new("slot"), b"x")
            .expect_err("a directory is not a writable artifact");
        assert!(matches!(error, WorkspaceError::NotRegularFile(_)));
    }

    #[test]
    fn write_artifact_is_exclusive_with_other_workspace_writes() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        let lock = WorkspaceLock::acquire(manager.root()).expect("lock");
        let error = manager
            .write_artifact(Path::new(".codeforge/evidence/bundle.json"), b"x")
            .expect_err("a busy workspace must refuse the write");
        assert!(matches!(error, WorkspaceError::WorkspaceBusy(_)));
        assert!(
            !temp
                .path()
                .join(".codeforge")
                .join("evidence")
                .join("bundle.json")
                .exists(),
            "a refused write must leave no artifact and no temporary file"
        );
        drop(lock);
        manager
            .write_artifact(Path::new(".codeforge/evidence/bundle.json"), b"x")
            .expect("the write succeeds once the lock is released");
    }

    /// A directory link pointing outside the workspace must not become the place
    /// where artifacts land. Junctions are used on Windows because
    /// `std::os::windows::fs::symlink_dir` needs a privilege this test cannot
    /// assume, while `mklink /J` does not.
    #[test]
    fn write_artifact_rejects_a_linked_directory_pointing_outside() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("workspace");
        fs::create_dir_all(root.join(".codeforge")).expect("root");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&outside).expect("outside");
        create_directory_link(&root.join(".codeforge").join("evidence"), &outside);

        let manager = WorkspaceManager::open(&root).expect("workspace");
        let error = manager
            .write_artifact(Path::new(".codeforge/evidence/bundle.json"), b"x")
            .expect_err("a linked directory must not redirect the write outside");
        assert!(matches!(error, WorkspaceError::OutsideWorkspace(_)));
        assert!(
            fs::read_dir(&outside).expect("outside").next().is_none(),
            "nothing may be created at the link target"
        );
    }

    fn create_directory_link(link: &Path, target: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).expect("symlink");
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .status()
                .expect("mklink /J");
            assert!(
                status.success(),
                "junction creation failed for {}; the test cannot pass vacuously",
                link.display()
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn relative_is_case_insensitive_on_windows() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("A.TXT"), "x").expect("write");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        let lower = PathBuf::from(manager.root().to_string_lossy().to_lowercase()).join("a.txt");
        assert_eq!(manager.relative(lower), PathBuf::from("a.txt"));
    }

    #[cfg(windows)]
    #[test]
    fn resolve_rejects_reserved_device_name_on_windows() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        let error = manager
            .resolve_checked(Path::new("CON.txt"))
            .expect_err("reserved device name must be rejected on Windows");
        assert!(matches!(error, WorkspaceError::ReservedDeviceName { .. }));
    }

    #[cfg(not(windows))]
    #[test]
    fn resolve_allows_reserved_like_name_on_unix() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("com1.c"), "x").expect("write");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        // On Unix "com1.c" is an ordinary file; the reserved-name rule is not applied.
        assert!(manager.resolve_checked(Path::new("com1.c")).is_ok());
    }
}
