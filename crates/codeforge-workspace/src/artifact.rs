//! Controlled writes into the workspace, and the lock that serializes them.
//!
//! The transaction path in `codeforge-transform` can only modify files that
//! already exist: `resolve_and_validate` canonicalizes the whole candidate and
//! reports any failure as `OutsideWorkspace`. Evidence artifacts are new files, so
//! they need a write path that can create them while keeping the same boundaries.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use codeforge_protocol::path::{RelativePath, WorkspacePath, path_within, relative_within};
use uuid::Uuid;

use crate::{WorkspaceError, WorkspaceManager, boundary_error, hash_bytes};

/// Check the lexical path before following any component. A Windows junction
/// is a reparse point even when it is not reported as a symbolic link.
pub fn reject_links(root: &Path, target: &Path) -> std::io::Result<()> {
    let refused = || {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "unsafe workspace path",
        )
    };
    let mut cursor = root.to_path_buf();
    for component in target
        .strip_prefix(root)
        .map_err(|_| refused())?
        .components()
    {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(refused());
        }
        cursor.push(component);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if is_link(&meta) => return Err(refused()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// A file produced through [`WorkspaceManager::write_artifact`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenArtifact {
    /// The artifact's resolved location, already proven to sit inside the
    /// workspace. The controlled type is the point: callers cannot hand a write
    /// target that nobody bound (ADR-0013).
    pub path: WorkspacePath,
    /// The relative path the caller asked for.
    pub relative_path: PathBuf,
    pub bytes: u64,
    /// SHA-256 of the bytes **read back from disk**, not of the bytes supplied.
    pub hash: String,
    /// `false` when an artifact carrying identical content was already on disk and
    /// was deliberately not rewritten, so a repeated export is idempotent.
    pub written: bool,
}

/// Serializes workspace mutations, evidence exports included.
///
/// `change_apply`, `undo` and artifact publication share this lock. It does not
/// stabilize source reads made before the caller takes it.
///
/// It takes a [`WorkspacePath`] rather than a `&Path` because the lock file is
/// itself a write: accepting an arbitrary root would let any caller drop
/// `.codeforge/workspace.lock` somewhere outside the workspace they were granted.
pub struct WorkspaceLock {
    path: PathBuf,
    token: String,
}

impl WorkspaceLock {
    pub fn acquire(workspace: &WorkspacePath) -> Result<Self, WorkspaceError> {
        Self::acquire_with_initializer(workspace, |file, token| {
            file.write_all(token.as_bytes())?;
            file.sync_all()
        })
    }

    fn acquire_with_initializer(
        workspace: &WorkspacePath,
        initialize: impl FnOnce(&mut fs::File, &str) -> std::io::Result<()>,
    ) -> Result<Self, WorkspaceError> {
        let path = workspace.root().join(".codeforge").join("workspace.lock");
        if let Some(parent) = path.parent() {
            reject_links(workspace.root(), parent)?;
            fs::create_dir_all(parent)?;
            reject_links(workspace.root(), parent)?;
        }
        let token = format!("{}-{}", std::process::id(), Uuid::new_v4());
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        match options.open(&path) {
            Ok(mut file) => {
                if let Err(error) = initialize(&mut file, &token) {
                    drop(file);
                    let _ = fs::remove_file(&path);
                    return Err(error.into());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(WorkspaceError::from(
                    crate::WorkspaceFailure::WorkspaceBusy(path),
                ));
            }
            Err(error) => return Err(error.into()),
        }
        Ok(Self { path, token })
    }
}

impl Drop for WorkspaceLock {
    fn drop(&mut self) {
        // Only remove the lock while it is still ours; a lock file that was
        // replaced belongs to whoever took it after a crash.
        if self
            .path
            .parent()
            .and_then(Path::parent)
            .is_some_and(|root| reject_links(root, &self.path).is_ok())
            && fs::read_to_string(&self.path).is_ok_and(|content| content == self.token)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub struct ArtifactWriter<'a> {
    workspace: &'a WorkspaceManager,
    lock: WorkspaceLock,
}

impl ArtifactWriter<'_> {
    pub fn write_artifact(
        &self,
        relative_path: &Path,
        bytes: &[u8],
    ) -> Result<WrittenArtifact, WorkspaceError> {
        self.workspace
            .write_artifact_inner(relative_path, bytes, Some(&self.lock), |_| {}, |_| {})
    }
}

impl WorkspaceManager {
    /// Holds the workspace lock across several individually published artifacts.
    pub fn lock_artifacts(&self) -> Result<ArtifactWriter<'_>, WorkspaceError> {
        let root = self.bound_root()?;
        self.enforce_ancestor_boundaries(&root.absolute().join(".codeforge/workspace.lock"))?;
        Ok(ArtifactWriter {
            workspace: self,
            lock: WorkspaceLock::acquire(&root)?,
        })
    }

    /// Writes a new artifact inside the workspace through the controlled path.
    ///
    /// Takes the workspace lock for the duration of the write, and can create files
    /// that do not exist yet, which [`WorkspaceManager::resolve_checked`] cannot.
    ///
    /// Content already on disk under the same name is left untouched and reported
    /// as `written: false`. Different content **does** replace the file, so a
    /// caller that must keep every version has to choose distinct names.
    pub fn write_artifact(
        &self,
        relative_path: &Path,
        bytes: &[u8],
    ) -> Result<WrittenArtifact, WorkspaceError> {
        self.write_artifact_with_hooks(relative_path, bytes, |_| {}, |_| {})
    }

    fn write_artifact_with_hooks(
        &self,
        relative_path: &Path,
        bytes: &[u8],
        before_readback: impl FnOnce(&Path),
        before_rename: impl FnOnce(&Path),
    ) -> Result<WrittenArtifact, WorkspaceError> {
        self.write_artifact_inner(relative_path, bytes, None, before_readback, before_rename)
    }

    fn write_artifact_inner(
        &self,
        relative_path: &Path,
        bytes: &[u8],
        existing_lock: Option<&WorkspaceLock>,
        before_readback: impl FnOnce(&Path),
        before_rename: impl FnOnce(&Path),
    ) -> Result<WrittenArtifact, WorkspaceError> {
        // One validator for the target's syntax, reserved names and traversal, and
        // the same one `codeforge-protocol` uses everywhere else.
        let relative = RelativePath::parse(relative_path)
            .map_err(|error| boundary_error(&self.root, error))?;
        let binding = WorkspacePath::bind_pending(&self.root, &relative)
            .map_err(|error| boundary_error(&self.root, error))?;
        let target = binding.absolute();

        self.enforce_ancestor_boundaries(target)?;
        if let Ok(metadata) = fs::symlink_metadata(target) {
            if is_link(&metadata) {
                return Err(WorkspaceError::from(
                    crate::WorkspaceFailure::OutsideWorkspace(target.to_path_buf()),
                ));
            }
            if !metadata.is_file() {
                return Err(WorkspaceError::from(
                    crate::WorkspaceFailure::NotRegularFile(target.to_path_buf()),
                ));
            }
        }

        let _writer = if existing_lock.is_none() {
            Some(self.lock_artifacts()?)
        } else {
            None
        };

        let hash = hash_bytes(bytes);
        if let Ok(persisted) = fs::read(target)
            && persisted == bytes
        {
            return Ok(WrittenArtifact {
                path: self.bind(target)?,
                relative_path: relative.to_pathbuf(),
                bytes: bytes.len() as u64,
                hash,
                written: false,
            });
        }

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = temporary_name(target);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        let file = options.open(&temporary)?;
        let _temporary_cleanup = TemporaryArtifact(temporary.clone());
        {
            let mut file = file;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        before_readback(&temporary);
        // Read the temporary file back before the rename so a truncated write, a
        // bad disk block or a stale page cannot silently become the artifact.
        let roundtrip = fs::read(&temporary)?;
        if roundtrip != bytes {
            return Err(WorkspaceError::from(
                crate::WorkspaceFailure::ArtifactCorrupted(target.to_path_buf()),
            ));
        }
        before_rename(target);
        fs::rename(&temporary, target)?;
        #[cfg(unix)]
        if let Some(parent) = target.parent()
            && let Ok(directory) = fs::File::open(parent)
        {
            let _ = directory.sync_all();
        }
        Ok(WrittenArtifact {
            path: self.bind(target)?,
            relative_path: relative.to_pathbuf(),
            bytes: bytes.len() as u64,
            hash: hash_bytes(&roundtrip),
            written: true,
        })
    }

    /// Rejects any existing ancestor of `target` that is a link, or that resolves
    /// outside the workspace.
    ///
    /// The walk uses `symlink_metadata` rather than `exists`: a dangling symlink
    /// reports `exists() == false`, so an `exists`-based walk would step over it
    /// and `create_dir_all` would then build the artifact directory at the link
    /// target, outside the workspace.
    fn enforce_ancestor_boundaries(&self, target: &Path) -> Result<(), WorkspaceError> {
        let mut ancestor = target.parent();
        while let Some(candidate) = ancestor {
            if let Ok(metadata) = fs::symlink_metadata(candidate) {
                if is_link(&metadata) {
                    return Err(WorkspaceError::from(
                        crate::WorkspaceFailure::OutsideWorkspace(candidate.to_path_buf()),
                    ));
                }
                let canonical = fs::canonicalize(candidate)?;
                match relative_within(&self.root, &canonical) {
                    // Reaching the workspace root is the boundary; walking further
                    // up would judge directories this workspace does not own. A path
                    // with no relative form that is nonetheless within the root can
                    // only be the root itself.
                    None if path_within(&self.root, &canonical) => return Ok(()),
                    Some(_) => {}
                    None => {
                        return Err(WorkspaceError::from(
                            crate::WorkspaceFailure::OutsideWorkspace(candidate.to_path_buf()),
                        ));
                    }
                }
            }
            ancestor = candidate.parent();
        }
        Ok(())
    }
}

struct TemporaryArtifact(PathBuf);

impl Drop for TemporaryArtifact {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn temporary_name(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "artifact".to_owned());
    target.with_file_name(format!(".{name}.{}.tmp", Uuid::new_v4()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_lock_initialization_releases_incomplete_lock() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        let root = manager.bound_root().expect("bound workspace");
        let result = WorkspaceLock::acquire_with_initializer(&root, |file, _| {
            file.write_all(b"partial")?;
            Err(std::io::Error::other(
                "injected lock initialization failure",
            ))
        });
        assert!(
            matches!(result, Err(WorkspaceError::Io(error)) if error.to_string() == "injected lock initialization failure")
        );
        assert!(!temp.path().join(".codeforge/workspace.lock").exists());
        manager
            .write_artifact(Path::new(".codeforge/evidence/retry.json"), b"{}")
            .expect("retry after initialization failure");
    }

    #[test]
    fn corrupted_readback_cleans_temporary_and_preserves_previous_artifact() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        let relative = Path::new(".codeforge/evidence/bundle.json");
        manager.write_artifact(relative, b"old").expect("initial");
        let error = manager
            .write_artifact_with_hooks(
                relative,
                b"new",
                |temporary| fs::write(temporary, b"corrupted").expect("inject corruption"),
                |_| {},
            )
            .expect_err("readback must reject corruption");
        assert!(matches!(
            error.failure(),
            Some(crate::WorkspaceFailure::ArtifactCorrupted(_))
        ));
        assert_eq!(
            fs::read(temp.path().join(relative)).expect("previous"),
            b"old"
        );
        assert_eq!(
            fs::read_dir(temp.path().join(".codeforge/evidence"))
                .expect("evidence")
                .count(),
            1
        );
        assert!(!temp.path().join(".codeforge/workspace.lock").exists());
        manager.write_artifact(relative, b"new").expect("retry");
        assert_eq!(fs::read(temp.path().join(relative)).expect("new"), b"new");
    }

    #[test]
    fn unreadable_temporary_preserves_previous_artifact_and_releases_lock() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        let relative = Path::new(".codeforge/evidence/bundle.json");
        manager.write_artifact(relative, b"old").expect("initial");
        let error = manager
            .write_artifact_with_hooks(
                relative,
                b"new",
                |temporary| fs::remove_file(temporary).expect("remove temporary"),
                |_| {},
            )
            .expect_err("readback must fail for a missing file");
        assert!(matches!(error, WorkspaceError::Io(_)));
        assert_eq!(
            fs::read(temp.path().join(relative)).expect("previous"),
            b"old"
        );
        assert_eq!(
            fs::read_dir(temp.path().join(".codeforge/evidence"))
                .expect("evidence")
                .count(),
            1
        );
        assert!(!temp.path().join(".codeforge/workspace.lock").exists());
        manager.write_artifact(relative, b"new").expect("retry");
        assert_eq!(fs::read(temp.path().join(relative)).expect("new"), b"new");
    }

    #[test]
    fn failed_rename_cleans_temporary_and_releases_lock_for_retry() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = WorkspaceManager::open(temp.path()).expect("workspace");
        let relative = Path::new(".codeforge/evidence/bundle.json");
        let error = manager
            .write_artifact_with_hooks(
                relative,
                b"new",
                |_| {},
                |target| {
                    fs::create_dir(target).expect("inject directory target");
                },
            )
            .expect_err("file cannot replace a directory");
        assert!(matches!(error, WorkspaceError::Io(_)));
        let target = temp.path().join(relative);
        assert!(target.is_dir());
        assert_eq!(fs::read_dir(&target).expect("target").count(), 0);
        assert_eq!(
            fs::read_dir(temp.path().join(".codeforge/evidence"))
                .expect("evidence")
                .count(),
            1
        );
        assert!(!temp.path().join(".codeforge/workspace.lock").exists());
        fs::remove_dir(&target).expect("remove injected directory");
        manager.write_artifact(relative, b"new").expect("retry");
        assert_eq!(fs::read(&target).expect("new"), b"new");
    }
}
