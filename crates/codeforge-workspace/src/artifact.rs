//! Controlled writes into the workspace, and the lock that serializes them.
//!
//! The transaction path in `codeforge-transform` can only modify files that
//! already exist: `resolve_and_validate` canonicalizes the whole candidate and
//! reports any failure as `OutsideWorkspace`. Evidence artifacts are new files, so
//! they need a write path that can create them while keeping the same boundaries.

use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use uuid::Uuid;

use crate::{
    WorkspaceError, WorkspaceManager, enforce_reserved_names, hash_bytes, strip_prefix_components,
};

/// A file produced through [`WorkspaceManager::write_artifact`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenArtifact {
    /// Canonical absolute path of the file on disk.
    pub path: PathBuf,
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
/// This is what stops an export from capturing a half-applied change:
/// `change_apply` and `undo` take the same lock, so an export that runs while an
/// apply is in flight fails with [`WorkspaceError::WorkspaceBusy`] instead of
/// recording a mixed snapshot.
pub struct WorkspaceLock {
    path: PathBuf,
    token: String,
}

impl WorkspaceLock {
    pub fn acquire(workspace_root: &Path) -> Result<Self, WorkspaceError> {
        let path = workspace_root.join(".codeforge").join("workspace.lock");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let token = format!("{}-{}", std::process::id(), Uuid::new_v4());
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        match options.open(&path) {
            Ok(mut file) => {
                file.write_all(token.as_bytes())?;
                file.sync_all()?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(WorkspaceError::WorkspaceBusy(path));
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
        if fs::read_to_string(&self.path).is_ok_and(|content| content == self.token) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl WorkspaceManager {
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
        enforce_reserved_names(relative_path)?;
        if relative_path.is_absolute() {
            return Err(WorkspaceError::OutsideWorkspace(
                relative_path.to_path_buf(),
            ));
        }
        if relative_path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(WorkspaceError::OutsideWorkspace(
                relative_path.to_path_buf(),
            ));
        }

        let target = self.root.join(relative_path);
        self.enforce_ancestor_boundaries(&target)?;
        if let Ok(metadata) = fs::symlink_metadata(&target) {
            if metadata.file_type().is_symlink() {
                return Err(WorkspaceError::OutsideWorkspace(target));
            }
            if !metadata.is_file() {
                return Err(WorkspaceError::NotRegularFile(target));
            }
        }

        let _lock = WorkspaceLock::acquire(&self.root)?;

        let hash = hash_bytes(bytes);
        if let Ok(persisted) = fs::read(&target)
            && persisted == bytes
        {
            return Ok(WrittenArtifact {
                path: fs::canonicalize(&target)?,
                relative_path: relative_path.to_path_buf(),
                bytes: bytes.len() as u64,
                hash,
                written: false,
            });
        }

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = temporary_name(&target);
        {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            let mut file = options.open(&temporary)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        // Read the temporary file back before the rename so a truncated write, a
        // bad disk block or a stale page cannot silently become the artifact.
        let roundtrip = fs::read(&temporary)?;
        if roundtrip != bytes {
            let _ = fs::remove_file(&temporary);
            return Err(WorkspaceError::ArtifactCorrupted(target));
        }
        fs::rename(&temporary, &target)?;
        #[cfg(unix)]
        if let Some(parent) = target.parent()
            && let Ok(directory) = fs::File::open(parent)
        {
            let _ = directory.sync_all();
        }
        Ok(WrittenArtifact {
            path: fs::canonicalize(&target)?,
            relative_path: relative_path.to_path_buf(),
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
                if metadata.file_type().is_symlink() {
                    return Err(WorkspaceError::OutsideWorkspace(candidate.to_path_buf()));
                }
                let canonical = fs::canonicalize(candidate)?;
                match strip_prefix_components(&self.root, &canonical) {
                    // Reaching the workspace root is the boundary; walking further
                    // up would judge directories this workspace does not own.
                    Some(remaining) if remaining.as_os_str().is_empty() => return Ok(()),
                    Some(_) => {}
                    None => return Err(WorkspaceError::OutsideWorkspace(candidate.to_path_buf())),
                }
            }
            ancestor = candidate.parent();
        }
        Ok(())
    }
}

fn temporary_name(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "artifact".to_owned());
    target.with_file_name(format!(".{name}.{}.tmp", Uuid::new_v4()))
}
