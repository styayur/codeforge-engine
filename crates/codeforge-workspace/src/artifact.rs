//! Controlled writes into the workspace, and the lock that serializes them.
//!
//! The transaction path in `codeforge-transform` can only modify files that
//! already exist: `resolve_and_validate` canonicalizes the whole candidate and
//! reports any failure as `OutsideWorkspace`. Evidence artifacts are new files, so
//! they need a write path that can create them while keeping the same boundaries.

mod exchange;
pub use exchange::exchange;

use std::fs;
use std::io::{self, Write};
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

#[derive(Clone, Copy)]
enum Publication<'a> {
    ReplaceCurrent,
    Compare(Option<&'a [u8]>),
    Immutable,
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
        self.workspace.write_artifact_inner(
            relative_path,
            bytes,
            Some(&self.lock),
            Publication::ReplaceCurrent,
            |_| {},
            |_| {},
        )
    }

    /// Publish only against the snapshot authorized by the caller. Absence
    /// means create-only, even if a writer appears after the initial check.
    pub fn write_if_unchanged(
        &self,
        relative_path: &Path,
        original: Option<&[u8]>,
        bytes: &[u8],
    ) -> Result<WrittenArtifact, WorkspaceError> {
        self.workspace.write_artifact_inner(
            relative_path,
            bytes,
            Some(&self.lock),
            Publication::Compare(original),
            |_| {},
            |_| {},
        )
    }

    /// A content-addressed name can only be created or reused byte for byte.
    pub fn publish_immutable(
        &self,
        relative_path: &Path,
        bytes: &[u8],
    ) -> Result<WrittenArtifact, WorkspaceError> {
        self.workspace.write_artifact_inner(
            relative_path,
            bytes,
            Some(&self.lock),
            Publication::Immutable,
            |_| {},
            |_| {},
        )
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
        self.write_artifact_inner(
            relative_path,
            bytes,
            None,
            Publication::ReplaceCurrent,
            before_readback,
            before_rename,
        )
    }

    fn write_artifact_inner(
        &self,
        relative_path: &Path,
        bytes: &[u8],
        existing_lock: Option<&WorkspaceLock>,
        publication: Publication<'_>,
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
        let persisted = read_regular(&self.root, target)?;
        match publication {
            Publication::Compare(original) if persisted.as_deref() != original => {
                return Err(changed(target).into());
            }
            Publication::Immutable if persisted.as_deref().is_some_and(|old| old != bytes) => {
                return Err(changed(target).into());
            }
            _ => {}
        }
        if persisted.as_deref() == Some(bytes) {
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
        let mut cleanup = TemporaryArtifact(Some(temporary.clone()));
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
        reject_links(&self.root, target)?;
        reject_links(&self.root, &temporary)?;
        let written = if let Some(original) = persisted {
            let displaced = exchange(&self.root, target, &temporary)?;
            // On Linux the former temporary name now belongs to the displaced
            // object. Do not let a scope guard destroy it on any error path.
            cleanup.0 = None;
            sync_parent(target)?;
            if read_regular(&self.root, &displaced)?.as_deref() != Some(original.as_slice()) {
                return Err(restore_conflict(&self.root, target, &displaced, bytes).into());
            }
            fs::remove_file(displaced)?;
            true
        } else {
            // Same-directory hard linking publishes a fully synced file with
            // create-only semantics on Linux and Windows. Unsupported filesystems
            // fail closed. No path is opened with truncate or replaced here.
            match fs::hard_link(&temporary, target) {
                Ok(()) => true,
                Err(error)
                    if error.kind() == io::ErrorKind::AlreadyExists
                        && matches!(publication, Publication::Immutable)
                        && read_regular(&self.root, target)?.as_deref() == Some(bytes) =>
                {
                    false
                }
                Err(error) => return Err(error.into()),
            }
        };
        drop(cleanup);
        sync_parent(target)?;
        Ok(WrittenArtifact {
            path: self.bind(target)?,
            relative_path: relative.to_pathbuf(),
            bytes: bytes.len() as u64,
            hash: hash_bytes(&roundtrip),
            written,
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

fn read_regular(root: &Path, path: &Path) -> io::Result<Option<Vec<u8>>> {
    reject_links(root, path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => fs::read(path).map(Some),
        Ok(_) => Err(io::Error::other("expected a regular artifact")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn sync_parent(_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(parent) = _path.parent() {
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn changed(target: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("artifact changed since review: {}", target.display()),
    )
}

// Restore the outside writer only if our own bytes are still visible. A
// competing second edit is retained under the reverse exchange's backup name.
fn restore_conflict(root: &Path, target: &Path, displaced: &Path, proposed: &[u8]) -> io::Error {
    let retained = |other: &Path| {
        io::Error::other(format!(
            "concurrent edits retained at {} and {}",
            target.display(),
            other.display()
        ))
    };
    if !matches!(read_regular(root, target), Ok(Some(bytes)) if bytes == proposed) {
        return retained(displaced);
    }
    let Ok(second) = exchange(root, target, displaced) else {
        return retained(displaced);
    };
    if !matches!(read_regular(root, &second), Ok(Some(bytes)) if bytes == proposed) {
        return retained(&second);
    }
    if let Err(error) = fs::remove_file(&second).and_then(|()| sync_parent(target)) {
        return error;
    }
    changed(target)
}

struct TemporaryArtifact(Option<PathBuf>);

impl Drop for TemporaryArtifact {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_file(path);
        }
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

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn editor_save_at_final_exchange_is_restored_before_returning_conflict() {
        let temp = tempfile::tempdir().unwrap();
        let manager = WorkspaceManager::open(temp.path()).unwrap();
        let relative = Path::new(".codeforge/baseline.json");
        let target = manager.root().join(relative);
        let writer = manager.lock_artifacts().unwrap();
        writer
            .write_if_unchanged(relative, None, b"original")
            .unwrap();
        for policy in [
            Publication::Compare(Some(b"original")),
            Publication::ReplaceCurrent,
        ] {
            let error = manager
                .write_artifact_inner(
                    relative,
                    b"proposed",
                    Some(&writer.lock),
                    policy,
                    |_| {},
                    |path| {
                        let edit = path.with_extension("editor");
                        fs::write(&edit, b"external").unwrap();
                        fs::rename(edit, path).unwrap();
                    },
                )
                .expect_err("the exchanged object was not the reviewed one");
            assert!(
                matches!(error, WorkspaceError::Io(ref error) if error.kind()==io::ErrorKind::AlreadyExists),
                "{error}"
            );
            assert_eq!(fs::read(&target).unwrap(), b"external");
            assert!(
                writer
                    .write_if_unchanged(relative, Some(b"original"), b"stale")
                    .is_err()
            );
            writer
                .write_if_unchanged(relative, Some(b"external"), b"original")
                .unwrap();
        }
        writer.write_artifact(relative, b"authorized").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"authorized");
        drop(writer);
        assert_eq!(fs::read_dir(target.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn publish_new_never_overwrites_an_editor_or_immutable_name() {
        let temp = tempfile::tempdir().unwrap();
        let manager = WorkspaceManager::open(temp.path()).unwrap();
        let relative = Path::new(".codeforge/evidence/manifest.json");
        let target = manager.root().join(relative);
        let writer = manager.lock_artifacts().unwrap();
        for policy in [
            Publication::Immutable,
            Publication::Compare(None),
            Publication::ReplaceCurrent,
        ] {
            manager
                .write_artifact_inner(
                    relative,
                    b"proposed",
                    Some(&writer.lock),
                    policy,
                    |_| {},
                    |path| fs::write(path, b"external").unwrap(),
                )
                .expect_err("a racing create cannot be overwritten");
            assert_eq!(fs::read(&target).unwrap(), b"external");
            assert!(writer.publish_immutable(relative, b"other").is_err());
            assert!(
                !writer
                    .publish_immutable(relative, b"external")
                    .unwrap()
                    .written
            );
            fs::remove_file(&target).unwrap();
        }
        let same = manager
            .write_artifact_inner(
                relative,
                b"same",
                Some(&writer.lock),
                Publication::Immutable,
                |_| {},
                |path| fs::write(path, b"same").unwrap(),
            )
            .unwrap();
        assert!(!same.written);
        assert_eq!(fs::read(&target).unwrap(), b"same");
        assert_eq!(fs::read_dir(target.parent().unwrap()).unwrap().count(), 1);
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn later_edit_prevents_reverse_exchange_and_keeps_both_versions() {
        let temp = tempfile::tempdir().unwrap();
        let manager = WorkspaceManager::open(temp.path()).unwrap();
        let _writer = manager.lock_artifacts().unwrap();
        let target = manager.root().join("report.json");
        let staged = temporary_name(&target);
        fs::write(&target, b"first editor").unwrap();
        fs::write(&staged, b"proposed").unwrap();
        let displaced = exchange(manager.root(), &target, &staged).unwrap();
        fs::write(&target, b"second editor").unwrap();
        let error = restore_conflict(manager.root(), &target, &displaced, b"proposed");
        assert!(error.to_string().contains("retained"));
        assert_eq!(fs::read(&target).unwrap(), b"second editor");
        assert_eq!(fs::read(&displaced).unwrap(), b"first editor");
    }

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
