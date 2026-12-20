//! Preview-first transactional editing, unified patch generation, and persistent undo.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use codeforge_protocol::path::{PathBoundary, RelativePath, WorkspacePath};
use codeforge_protocol::{
    BenchmarkResult, CancellationToken, FilePatch, Patch, StoredTransactionRecord, TextEdit,
    Timestamp, TransactionFile, Transformation, VerificationResult,
};
use sha2::{Digest, Sha256};
use similar::{ChangeTag, TextDiff};
use uuid::Uuid;

mod operation;
mod replace;
pub use operation::OperationTransaction;

#[derive(Debug, thiserror::Error)]
pub enum TransformError {
    #[error("workspace path does not exist: {0}")]
    MissingWorkspace(PathBuf),
    #[error("edit target is outside the workspace: {0}")]
    OutsideWorkspace(PathBuf),
    #[error("edit range {start}..{end} is outside file {file}")]
    RangeOutsideFile {
        file: PathBuf,
        start: usize,
        end: usize,
    },
    #[error("edit ranges overlap in {0}")]
    OverlappingEdits(PathBuf),
    #[error("edit offsets do not fall on UTF-8 character boundaries in {0}")]
    InvalidUtf8Boundary(PathBuf),
    #[error("file changed after preview: {0}")]
    StalePreview(PathBuf),
    #[error("verification failed; apply was rejected unless force is enabled")]
    VerificationRejected,
    #[error("transaction not found: {0}")]
    TransactionNotFound(String),
    #[error("transaction cannot be undone because workspace files changed: {0}")]
    UndoConflict(PathBuf),
    #[error("transaction data is corrupt: {0}")]
    CorruptTransaction(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
/// Additional refusal details carried through the existing I/O variant so
/// downstream exhaustive matches on the public error remain valid.
#[derive(Debug, thiserror::Error)]
pub enum TransformFailure {
    #[error("apply was cancelled after touching {0} file(s)")]
    Cancelled(usize),
    #[error("invalid transaction id: {0}")]
    InvalidTransactionId(String),
    #[error("edit target uses a Windows reserved device name ({name}): {path:?}")]
    ReservedDeviceName { name: String, path: PathBuf },
    #[error("workspace is busy with another transaction: {0}")]
    WorkspaceBusy(PathBuf),
}
impl From<TransformFailure> for TransformError {
    fn from(detail: TransformFailure) -> Self {
        Self::Io(std::io::Error::other(detail))
    }
}
impl TransformError {
    pub fn failure(&self) -> Option<&TransformFailure> {
        if let Self::Io(error) = self {
            error.get_ref()?.downcast_ref()
        } else {
            None
        }
    }
}

#[derive(Debug, Clone)]
pub struct PreparedFile {
    /// Display path. Apply rebinds the relative path before accessing disk.
    pub path: PathBuf,
    pub relative_path: PathBuf,
    pub before: String,
    pub after: String,
    pub before_hash: String,
    pub after_hash: String,
}

#[derive(Debug, Clone)]
pub struct PreparedChange {
    pub patch: Patch,
    pub files: Vec<PreparedFile>,
}

#[derive(Debug, Clone, Default)]
pub struct ApplyOptions {
    pub force: bool,
}

#[derive(Debug, Clone)]
pub struct TransactionManager {
    workspace_root: PathBuf,
    root: WorkspacePath,
    operation: Option<(Uuid, Uuid)>,
}

// A failed barrier after a rename is an indeterminate commit. Never remove
// the record or assume a rollback is safe on that basis alone.
fn sync_parent(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    fs::File::open(path.parent().ok_or(std::io::ErrorKind::InvalidInput)?)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path; // No portable directory flush on Windows.
    Ok(())
}

impl TransactionManager {
    pub fn new(workspace_root: impl AsRef<Path>) -> Result<Self, TransformError> {
        let root = workspace_root.as_ref();
        if !root.is_dir() {
            return Err(TransformError::MissingWorkspace(root.to_path_buf()));
        }
        let workspace_root = root.canonicalize()?;
        let root = WorkspacePath::bind(&workspace_root, &workspace_root)
            .map_err(|_| TransformError::MissingWorkspace(workspace_root.clone()))?;
        Ok(Self {
            workspace_root,
            root,
            operation: None,
        })
    }

    pub fn preview(
        &self,
        transformations: &[Transformation],
    ) -> Result<PreparedChange, TransformError> {
        let mut grouped = BTreeMap::<WorkspacePath, Vec<TextEdit>>::new();
        for transformation in transformations {
            for file_edit in &transformation.edits {
                let path = self.resolve_and_validate(&file_edit.file)?;
                grouped
                    .entry(path)
                    .or_default()
                    .extend(file_edit.edits.clone());
            }
        }

        let mut prepared_files = Vec::with_capacity(grouped.len());
        let mut file_patches = Vec::with_capacity(grouped.len());
        for (path, mut edits) in grouped {
            edits.sort_by_key(|edit| edit.range.start_byte);
            validate_edits(path.absolute(), &edits)?;
            let before = fs::read_to_string(path.absolute())?;
            let after = apply_edits(path.absolute(), &before, &edits)?;
            let before_hash = hash_text(&before);
            let after_hash = hash_text(&after);
            let relative_path = relative_form(&path);
            file_patches.push(file_patch(&relative_path, &before, &after));
            prepared_files.push(PreparedFile {
                path: path.absolute().to_owned(),
                relative_path,
                before,
                after,
                before_hash,
                after_hash,
            });
        }

        let additions = file_patches.iter().map(|patch| patch.additions).sum();
        let deletions = file_patches.iter().map(|patch| patch.deletions).sum();
        let patch = Patch {
            id: Uuid::new_v4().to_string(),
            transformation_ids: transformations
                .iter()
                .map(|transformation| transformation.id.clone())
                .collect(),
            files: file_patches,
            additions,
            deletions,
        };
        Ok(PreparedChange {
            patch,
            files: prepared_files,
        })
    }

    pub fn apply(
        &self,
        prepared: &PreparedChange,
        title: impl Into<String>,
        verification: VerificationResult,
        benchmarks: Vec<BenchmarkResult>,
        options: ApplyOptions,
    ) -> Result<codeforge_protocol::TransactionRecord, TransformError> {
        self.apply_with_cancellation(prepared, title, verification, benchmarks, options, None)
            .map(Into::into)
    }
    pub fn apply_with_cancellation(
        &self,
        prepared: &PreparedChange,
        title: impl Into<String>,
        verification: VerificationResult,
        benchmarks: Vec<BenchmarkResult>,
        options: ApplyOptions,
        cancellation: Option<CancellationToken>,
    ) -> Result<StoredTransactionRecord, TransformError> {
        if cancellation.as_ref().is_some_and(|t| t.is_cancelled()) {
            return Err(TransformError::from(crate::TransformFailure::Cancelled(0)));
        }
        if !options.force && !verification.accepted() {
            return Err(TransformError::VerificationRejected);
        }

        let _lock = acquire_lock(&self.root)?;

        self.ensure_no_pending()?;
        let (operation_id, request_id) = self
            .operation
            .unwrap_or_else(|| (Uuid::new_v4(), Uuid::new_v4()));
        let prior = if self.operation.is_some() {
            // Serialized with the commit. Two processes cannot consume the same preview.
            let entries = self.operation_history(operation_id)?;
            if entries
                .iter()
                .any(|entry| entry.preview_id == prepared.patch.id)
            {
                return Err(TransformError::StalePreview(
                    prepared.patch.id.clone().into(),
                ));
            }
            entries
        } else {
            Vec::new()
        };
        let mut targets = Vec::with_capacity(prepared.files.len());
        for file in &prepared.files {
            let target = self.resolve_and_validate(&file.relative_path)?;
            if target.absolute() != file.path {
                return Err(TransformError::OutsideWorkspace(file.path.clone()));
            }
            let current = fs::read_to_string(target.absolute())?;
            targets.push(target);
            if hash_text(&current) != file.before_hash {
                return Err(TransformError::StalePreview(file.relative_path.clone()));
            }
        }

        // PreparedChange is public. Never trust a caller-modified diff,
        // replacement, path list, or rollback image, even with force enabled.
        let patches: Vec<_> = prepared
            .files
            .iter()
            .map(|f| file_patch(&f.relative_path, &f.before, &f.after))
            .collect();
        if patches != prepared.patch.files
            || prepared.patch.additions != patches.iter().map(|p| p.additions).sum::<usize>()
            || prepared.patch.deletions != patches.iter().map(|p| p.deletions).sum::<usize>()
            || prepared
                .files
                .iter()
                .zip(&patches)
                .any(|(f, p)| f.after_hash != p.after_hash || f.before_hash != p.before_hash)
            || targets
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != targets.len()
        {
            return Err(TransformError::CorruptTransaction(
                prepared.patch.id.clone(),
            ));
        }
        let mut transaction = StoredTransactionRecord {
            evidence: Some(codeforge_protocol::TransactionEvidence {
                sensitivity: "sensitive".into(),
                sequence: prior.len() as u64,
                prev_hash: prior
                    .last()
                    .map(|e| e.integrity.clone())
                    .unwrap_or_default(),
                schema_version: 1,
                evidence_id: Uuid::new_v4(),
                operation_id,
                request_id,
                workspace_hash: self.workspace_hash(),
                preview_id: prepared.patch.id.clone(),
                codeforge_version: env!("CARGO_PKG_VERSION").to_owned(),
            }),
            id: Uuid::new_v4().to_string(),
            created_at: Timestamp::now(),
            title: title.into(),
            patch: prepared.patch.clone(),
            verification,
            benchmarks,
            files: prepared
                .files
                .iter()
                .map(|file| TransactionFile {
                    path: file.relative_path.clone(),
                    before_hash: file.before_hash.clone(),
                    after_hash: file.after_hash.clone(),
                    before: file.before.clone(),
                    after: file.after.clone(),
                })
                .collect(),
            integrity: None,
        };
        transaction.integrity = Some(integrity_of(&transaction)?);

        if cancellation.as_ref().is_some_and(|t| t.is_cancelled()) {
            // CN-02: history is a side effect too; skip the write entirely.
            return Err(TransformError::from(crate::TransformFailure::Cancelled(0)));
        }
        let pending = self.history_path(&transaction.id).with_extension("pending");
        self.stage_record(&transaction, &pending)?;
        #[cfg(test)]
        if std::env::var_os("ERGONDESU_TEST_PRE_COMMIT").as_deref()
            == Some(self.workspace_root.as_os_str())
        {
            std::process::exit(84);
        }
        let mut written = Vec::<PathBuf>::new();
        for (file, target) in prepared.files.iter().zip(targets) {
            if cancellation.as_ref().is_some_and(|t| t.is_cancelled()) {
                // CN-02: no further writes after the token fires. Roll the
                // files we already touched back to their pre-apply bytes and
                // drop the history record so `undo` never sees a half-run.
                self.rollback(&transaction.id, prepared, &written);
                return Err(TransformError::from(crate::TransformFailure::Cancelled(
                    written.len(),
                )));
            }
            if let Err(error) = self.replace(&target, &file.before_hash, &file.after) {
                self.rollback(&transaction.id, prepared, &written);
                return Err(error);
            }
            written.push(target.absolute().to_path_buf());
            #[cfg(test)]
            if std::env::var_os("ERGONDESU_TEST_INTERRUPTED_APPLY").as_deref()
                == Some(self.workspace_root.as_os_str())
            {
                std::process::exit(86);
            }
        }
        if cancellation.as_ref().is_some_and(|t| t.is_cancelled()) {
            self.rollback(&transaction.id, prepared, &written);
            return Err(TransformError::from(crate::TransformFailure::Cancelled(
                written.len(),
            )));
        }
        for file in &prepared.files {
            if !self.matches_file(&file.path, &file.after_hash) {
                self.rollback(&transaction.id, prepared, &written);
                return Err(TransformError::StalePreview(file.relative_path.clone()));
            }
        }
        let history = self.history_path(&transaction.id);
        if let Err(error) = fs::rename(&pending, &history) {
            self.rollback(&transaction.id, prepared, &written);
            return Err(error.into());
        }
        // The commit point includes its operation evidence. No cache or index update
        // is needed to find it, including after a crash before the reply.
        sync_parent(&history).map_err(|e| {
            std::io::Error::other(format!(
                "transaction {} committed, directory sync unconfirmed: {e}",
                transaction.id
            ))
        })?;
        #[cfg(test)]
        if std::env::var_os("ERGONDESU_TEST_POST_COMMIT").as_deref()
            == Some(self.workspace_root.as_os_str())
        {
            std::process::exit(85);
        }
        Ok(transaction)
    }

    fn matches_file(&self, path: &Path, expected: &str) -> bool {
        codeforge_workspace::artifact::reject_links(&self.workspace_root, path).is_ok()
            && fs::read_to_string(path).is_ok_and(|current| hash_text(&current) == expected)
    }

    fn replace(
        &self,
        target: &WorkspacePath,
        expected: &str,
        content: &str,
    ) -> Result<(), TransformError> {
        let path = target.absolute();
        codeforge_workspace::artifact::reject_links(&self.workspace_root, path)?;
        let original = fs::metadata(path)?;
        let permissions = original.permissions();
        if permissions.readonly() {
            return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into());
        }
        let mut staged = tempfile::NamedTempFile::new_in(
            path.parent()
                .ok_or_else(|| TransformError::OutsideWorkspace(path.into()))?,
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let replacement = staged.as_file().metadata()?;
            if original.uid() != replacement.uid()
                || original.gid() != replacement.gid()
                || original.nlink() != 1
                || original.mode() & 0o6000 != 0
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "cannot safely preserve ownership, links or special mode bits",
                )
                .into());
            }
        }
        #[cfg(target_os = "linux")]
        {
            ensure_plain_metadata(&fs::File::open(path)?)?;
            ensure_plain_metadata(staged.as_file())?;
        }
        #[cfg(windows)]
        if file_security(path)? != file_security(staged.path())? {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "replacement would change the file security descriptor",
            )
            .into());
        }
        staged.write_all(content.as_bytes())?;
        staged.as_file().set_permissions(permissions)?;
        staged.as_file().sync_all()?;
        #[cfg(windows)]
        let _deny_in_place_writers = {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ | FILE_SHARE_DELETE. Deny existing or new
            // in-place writers while still allowing ReplaceFileW.
            fs::OpenOptions::new()
                .read(true)
                .share_mode(1 | 4)
                .open(path)?
        };
        if !self.matches_file(path, expected) {
            return Err(TransformError::StalePreview(relative_form(target)));
        }
        self.install(staged, path, expected, content)
    }

    fn rollback(&self, transaction_id: &str, prepared: &PreparedChange, written: &[PathBuf]) {
        for written_path in written.iter().rev() {
            let Some(original) = prepared
                .files
                .iter()
                .find(|candidate| candidate.path.as_path() == written_path.as_path())
            else {
                continue;
            };
            // Only roll back files still carrying our written content; never
            // clobber a concurrent edit made after our write.
            if let Ok(target) = self.resolve_and_validate(&original.relative_path)
                && target.absolute() == written_path
            {
                let _ = self.replace(&target, &original.after_hash, &original.before);
            }
        }
        if prepared
            .files
            .iter()
            .all(|f| self.matches_file(&f.path, &f.before_hash))
        {
            let pending = self.history_path(transaction_id).with_extension("pending");
            if fs::rename(&pending, pending.with_extension("aborted")).is_ok() {
                let _ = sync_parent(&pending);
            }
        }
    }

    fn ensure_no_pending(&self) -> Result<(), TransformError> {
        let dir = self.history_dir();
        codeforge_workspace::artifact::reject_links(&self.workspace_root, &dir)?;
        if dir.try_exists()? {
            for item in fs::read_dir(dir)? {
                let path = item?.path();
                if path
                    .extension()
                    .is_some_and(|ext| ext == "pending" || ext == "undoing")
                {
                    return Err(std::io::Error::other(format!(
                        "incomplete transaction requires recovery: {}",
                        path.display()
                    ))
                    .into());
                }
            }
        }
        Ok(())
    }

    /// Resume an interrupted undo, or roll an interrupted apply back to the
    /// recorded preimage. Only explicitly selected, hash-bound files are touched.
    pub fn recover(&self, id: &str) -> Result<(), TransformError> {
        if !valid_transaction_id(id) {
            return Err(TransformError::CorruptTransaction(id.into()));
        }
        let _lock = acquire_lock(&self.root)?;
        let path = self.history_path(id);
        let pending = path.with_extension("pending");
        let undoing = path.with_extension("undoing");
        let aborted = path.with_extension("aborted");
        let revoked = path.with_extension("revoked");
        for file in [&path, &pending, &undoing, &aborted, &revoked] {
            codeforge_workspace::artifact::reject_links(&self.workspace_root, file)?;
        }
        let (source, finish) = match (
            pending.try_exists()?,
            undoing.try_exists()?,
            aborted.try_exists()?,
            revoked.try_exists()?,
        ) {
            (true, false, false, false) => (pending, Some(aborted)),
            (false, true, false, false) => (undoing, Some(revoked)),
            (false, false, true, false) => (aborted, None),
            (false, false, false, true) => (revoked, None),
            (false, false, false, false) => {
                return Err(TransformError::TransactionNotFound(id.to_owned()));
            }
            _ => return Err(TransformError::CorruptTransaction(id.into())),
        };
        let record: StoredTransactionRecord = serde_json::from_slice(&fs::read(&source)?)?;
        if record.id != id
            || record.integrity.is_none()
            || record.files.is_empty()
            || path.try_exists()?
        {
            return Err(TransformError::CorruptTransaction(id.into()));
        }
        self.verify_integrity(&record)?;
        self.require_workspace(&record)?;
        if finish.is_none() && source == path.with_extension("revoked") && record.evidence.is_some()
        {
            // The rename already committed the undo. Later writes can legitimately
            // change these files. Only recreate the receipt for this exact record.
            return self.record_revocation(&record);
        }
        let mut restore = Vec::new();
        for file in &record.files {
            let target = self.resolve_and_validate(&file.path)?;
            if self.matches_file(target.absolute(), &file.before_hash) {
                continue;
            }
            if finish.is_none() || !self.matches_file(target.absolute(), &file.after_hash) {
                return Err(TransformError::UndoConflict(file.path.clone()));
            }
            restore.push((target, file));
        }
        for (target, file) in restore {
            self.replace(&target, &file.after_hash, &file.before)?;
        }
        if let Some(finish) = finish {
            for file in &record.files {
                let target = self.resolve_and_validate(&file.path)?;
                if !self.matches_file(target.absolute(), &file.before_hash) {
                    return Err(TransformError::UndoConflict(file.path.clone()));
                }
            }
            fs::rename(source, &finish)?;
            sync_parent(&finish)?;
        }
        if path.with_extension("revoked").try_exists()? {
            self.record_revocation(&record)?;
        }
        Ok(())
    }

    pub fn undo(&self, id: &str) -> Result<codeforge_protocol::TransactionRecord, TransformError> {
        self.undo_verified(id).map(Into::into)
    }
    fn undo_verified(
        &self,
        transaction_id: &str,
    ) -> Result<StoredTransactionRecord, TransformError> {
        let _lock = acquire_lock(&self.root)?;
        self.ensure_no_pending()?;
        let transaction = self.load_history(transaction_id)?;
        self.require_workspace(&transaction)?;
        // Legacy records remain readable, but cannot authorize file replacement.
        if transaction.integrity.is_none() {
            return Err(TransformError::CorruptTransaction(transaction.id));
        }
        let mut targets = Vec::<(WorkspacePath, TransactionFile)>::new();
        for file in &transaction.files {
            // The write target comes from `.codeforge/history/*.json`, which is
            // repository content rather than a caller argument, so it has to pass
            // the same binding: a record pointing outside the workspace is refused
            // here, not at the `fs::write` below.
            let path = self.resolve_and_validate(&file.path)?;
            let current = fs::read_to_string(path.absolute())?;
            if hash_text(&current) != file.after_hash {
                return Err(TransformError::UndoConflict(file.path.clone()));
            }
            targets.push((path, file.clone()));
        }
        let history = self.history_path(transaction_id);
        let undoing = history.with_extension("undoing");
        let revoked = history.with_extension("revoked");
        if revoked.try_exists()? {
            return Err(TransformError::CorruptTransaction(transaction_id.into()));
        }
        fs::rename(&history, &undoing)?;
        sync_parent(&undoing)?;
        for (index, (target, file)) in targets.iter().enumerate() {
            if let Err(error) = self.replace(target, &file.after_hash, &file.before) {
                for (changed, prior) in targets[..index].iter().rev() {
                    let _ = self.replace(changed, &prior.before_hash, &prior.after);
                }
                if targets
                    .iter()
                    .all(|(path, f)| self.matches_file(path.absolute(), &f.after_hash))
                {
                    fs::rename(&undoing, &history)?;
                    sync_parent(&history)?;
                }
                return Err(error);
            }
        }
        for (target, file) in &targets {
            if !self.matches_file(target.absolute(), &file.before_hash) {
                return Err(TransformError::UndoConflict(file.path.clone()));
            }
        }
        fs::rename(undoing, &revoked)?;
        sync_parent(&revoked)?;
        self.record_revocation(&transaction)?;
        Ok(transaction)
    }

    pub fn history(&self) -> Result<Vec<codeforge_protocol::TransactionRecord>, TransformError> {
        Ok(self
            .verified_history()?
            .into_iter()
            .map(Into::into)
            .collect())
    }
    pub fn verified_history(&self) -> Result<Vec<StoredTransactionRecord>, TransformError> {
        let directory = self.history_dir();
        codeforge_workspace::artifact::reject_links(&self.workspace_root, &directory)?;
        if !directory.exists() {
            return Ok(Vec::new());
        }
        let mut records = Vec::new();
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            codeforge_workspace::artifact::reject_links(&self.workspace_root, &entry.path())?;
            match serde_json::from_str::<StoredTransactionRecord>(&fs::read_to_string(
                entry.path(),
            )?) {
                Ok(record) => {
                    if self.verify_integrity(&record).is_ok() {
                        records.push(record);
                    } else {
                        tracing::warn!(
                            path = %entry.path().display(),
                            "skipping transaction history with mismatched integrity hash"
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, path = %entry.path().display(), "skipping corrupt transaction history")
                }
            }
        }
        records.sort_by_key(|left| std::cmp::Reverse(left.created_at));
        Ok(records)
    }

    pub fn history_dir(&self) -> PathBuf {
        self.workspace_root.join(".codeforge").join("history")
    }

    pub fn history_path(&self, transaction_id: &str) -> PathBuf {
        self.history_dir().join(format!("{transaction_id}.json"))
    }

    /// Resolves `path` against the workspace and returns it only once containment
    /// is proven. Same algorithm as every other surface (`codeforge-protocol::path`),
    /// and the result is the bound type so `fs::write` has no other source.
    fn resolve_and_validate(&self, path: &Path) -> Result<WorkspacePath, TransformError> {
        let bound = WorkspacePath::bind(&self.workspace_root, path).map_err(|error| {
            let escaped = |target: &Path| self.workspace_root.join(target);
            match error {
                // An unresolvable target stays reported as an escape rather than as
                // missing: that is what this surface did before the controlled type
                // existed, and callers map it onto `CF_PATH_ESCAPE`.
                PathBoundary::Outside(target)
                | PathBoundary::InvalidRelative(target)
                | PathBoundary::Unresolvable { path: target, .. } => {
                    TransformError::OutsideWorkspace(escaped(&target))
                }
                PathBoundary::ReservedName { name, path } => {
                    TransformError::from(crate::TransformFailure::ReservedDeviceName { name, path })
                }
            }
        })?;
        let relative = relative_form(&bound);
        if relative.components().any(|part| {
            let name = part.as_os_str().to_string_lossy();
            let name = name.trim_end_matches([' ', '.']);
            name.eq_ignore_ascii_case(".codeforge") || name.eq_ignore_ascii_case(".git")
        }) {
            return Err(TransformError::OutsideWorkspace(relative));
        }
        Ok(bound)
    }

    #[cfg(test)]
    fn write_history(&self, transaction: &StoredTransactionRecord) -> Result<(), TransformError> {
        self.stage_record(transaction, &self.history_path(&transaction.id))
    }

    fn stage_record(
        &self,
        transaction: &StoredTransactionRecord,
        path: &Path,
    ) -> Result<(), TransformError> {
        codeforge_workspace::artifact::reject_links(&self.workspace_root, path)?;
        if path.try_exists()? {
            return Err(TransformError::CorruptTransaction(transaction.id.clone()));
        }
        fs::create_dir_all(self.history_dir())?;
        let temporary = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(transaction)?;
        {
            let mut file = fs::File::create_new(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        // TX-03: re-read the temp file before the atomic rename so a truncated
        // write, a bad disk block, or a stale page cannot silently poison the
        // transaction history.
        let roundtrip = fs::read(&temporary)?;
        if roundtrip != bytes {
            let _ = fs::remove_file(&temporary);
            return Err(TransformError::CorruptTransaction(transaction.id.clone()));
        }
        fs::rename(&temporary, path)?;
        sync_parent(path)?;
        sync_parent(&self.history_dir())?;
        sync_parent(&self.workspace_root.join(".codeforge"))?;
        Ok(())
    }

    fn load_history(
        &self,
        transaction_id: &str,
    ) -> Result<StoredTransactionRecord, TransformError> {
        if !valid_transaction_id(transaction_id) {
            return Err(TransformError::from(
                crate::TransformFailure::InvalidTransactionId(transaction_id.to_owned()),
            ));
        }
        let path = self.history_path(transaction_id);
        codeforge_workspace::artifact::reject_links(&self.workspace_root, &path)?;
        if !path.exists() {
            return Err(TransformError::TransactionNotFound(
                transaction_id.to_owned(),
            ));
        }
        let record: StoredTransactionRecord = serde_json::from_slice(&fs::read(path)?)?;
        if record.id != transaction_id {
            return Err(TransformError::CorruptTransaction(
                transaction_id.to_owned(),
            ));
        }
        self.verify_integrity(&record)?;
        Ok(record)
    }

    fn require_workspace(&self, record: &StoredTransactionRecord) -> Result<(), TransformError> {
        if record
            .evidence
            .as_ref()
            .is_some_and(|e| e.workspace_hash != self.workspace_hash())
        {
            return Err(TransformError::CorruptTransaction(record.id.clone()));
        }
        Ok(())
    }

    fn verify_integrity(&self, record: &StoredTransactionRecord) -> Result<(), TransformError> {
        if let Some(evidence) = &record.evidence
            && (evidence.schema_version != 1
                || evidence.sensitivity != "sensitive"
                || record.integrity.is_none()
                || evidence.preview_id != record.patch.id
                || evidence.preview_id.is_empty()
                || evidence.codeforge_version.is_empty()
                || evidence.workspace_hash.len() != 64)
        {
            return Err(TransformError::CorruptTransaction(record.id.clone()));
        }
        if let Some(expected) = &record.integrity
            && (integrity_of(record)? != *expected
                || record.files.iter().any(|file| {
                    hash_text(&file.before) != file.before_hash
                        || hash_text(&file.after) != file.after_hash
                }))
        {
            return Err(TransformError::CorruptTransaction(record.id.clone()));
        }
        Ok(())
    }
}

/// Exclusive workspace lock serializing `apply` and `undo` on a single
/// workspace. The lock file is created with `create_new` so a second holder
/// fails fast instead of interleaving writes. A process crash leaves the lock
/// behind, which is a deliberate fail-closed choice: the operator has to
/// remove the stale file and audit the workspace before retrying.
/// The workspace lock lives in `codeforge-workspace` so that controlled writes
/// outside the transaction path share a single owner. This keeps the transform
/// call sites and the `WorkspaceBusy` error variant unchanged.
fn acquire_lock(
    workspace: &WorkspacePath,
) -> Result<codeforge_workspace::WorkspaceLock, TransformError> {
    codeforge_workspace::WorkspaceLock::acquire(workspace).map_err(transform_lock_error)
}

fn transform_lock_error(error: codeforge_workspace::WorkspaceError) -> TransformError {
    if let Some(codeforge_workspace::WorkspaceFailure::WorkspaceBusy(path)) = error.failure() {
        return TransformFailure::WorkspaceBusy(path.clone()).into();
    }
    match error {
        codeforge_workspace::WorkspaceError::Io(io) => TransformError::Io(io),
        other => TransformError::Io(std::io::Error::other(other.to_string())),
    }
}

fn validate_edits(path: &Path, edits: &[TextEdit]) -> Result<(), TransformError> {
    for pair in edits.windows(2) {
        if pair[0].range.end_byte > pair[1].range.start_byte {
            return Err(TransformError::OverlappingEdits(path.to_path_buf()));
        }
    }
    Ok(())
}

fn apply_edits(path: &Path, source: &str, edits: &[TextEdit]) -> Result<String, TransformError> {
    let mut output = source.to_owned();
    for edit in edits.iter().rev() {
        let start = edit.range.start_byte;
        let end = edit.range.end_byte;
        if end > source.len() {
            return Err(TransformError::RangeOutsideFile {
                file: path.to_path_buf(),
                start,
                end,
            });
        }
        if !source.is_char_boundary(start) || !source.is_char_boundary(end) {
            return Err(TransformError::InvalidUtf8Boundary(path.to_path_buf()));
        }
        output.replace_range(start..end, &edit.replacement);
    }
    Ok(output)
}

fn file_patch(relative_path: &Path, before: &str, after: &str) -> FilePatch {
    let diff = TextDiff::from_lines(before, after);
    let mut additions = 0usize;
    let mut deletions = 0usize;
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => additions += 1,
            ChangeTag::Delete => deletions += 1,
            ChangeTag::Equal => {}
        }
    }
    let unified_diff = diff
        .unified_diff()
        .header(
            &format!("a/{}", relative_path.to_string_lossy().replace('\\', "/")),
            &format!("b/{}", relative_path.to_string_lossy().replace('\\', "/")),
        )
        .to_string();
    FilePatch {
        file: relative_path.to_owned(),
        before_hash: hash_text(before),
        after_hash: hash_text(after),
        additions,
        deletions,
        unified_diff,
    }
}

fn hash_text(source: &str) -> String {
    let digest = Sha256::digest(source.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn integrity_of(record: &StoredTransactionRecord) -> Result<String, serde_json::Error> {
    let mut canonical = record.clone();
    canonical.integrity = None;
    let bytes = serde_json::to_vec(&canonical)?;
    let digest = Sha256::digest(&bytes);
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

// Replacing a file with a fresh inode must not discard its access ACL
// or extended attributes. Refuse if the platform cannot prove the case safe.
#[cfg(target_os = "linux")]
fn ensure_plain_metadata(file: &fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn flistxattr(fd: i32, list: *mut std::ffi::c_char, size: usize) -> isize;
    }
    // SAFETY: this is a size-only query on a live borrowed descriptor.
    match unsafe { flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0) } {
        0 => Ok(()),
        -1 => Err(std::io::Error::last_os_error()),
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "replacement would discard extended file attributes",
        )),
    }
}

#[cfg(windows)]
fn file_security(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetFileSecurityW(
            path: *const u16,
            fields: u32,
            buffer: *mut u8,
            bytes: u32,
            required: *mut u32,
        ) -> i32;
    }
    // OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION
    const FIELDS: u32 = 1 | 2 | 4;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut size = 0;
    // SAFETY: the path is NUL-terminated and the second call writes at
    // most the exact number of bytes allocated from the size query.
    unsafe {
        GetFileSecurityW(wide.as_ptr(), FIELDS, std::ptr::null_mut(), 0, &mut size);
        if size == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut bytes = vec![0; size as usize];
        if GetFileSecurityW(wide.as_ptr(), FIELDS, bytes.as_mut_ptr(), size, &mut size) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        bytes.truncate(size as usize);
        Ok(bytes)
    }
}

fn valid_transaction_id(id: &str) -> bool {
    id.len() == 36
        && id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
}

/// The workspace-relative spelling a patch or history record should carry.
///
/// Falls back to the absolute path for the only case with no relative form, the
/// workspace root itself, which is what the stripped-prefix helper this replaces
/// did for anything it could not strip.
fn relative_form(path: &WorkspacePath) -> PathBuf {
    path.relative()
        .map(RelativePath::to_pathbuf)
        .unwrap_or_else(|| path.absolute().to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeforge_protocol::{
        Confidence, DiagnosticCategory, FileEdit, Language, Severity, SourceRange,
    };

    fn two_files(dir: &Path) -> (TransactionManager, PreparedChange) {
        let manager = TransactionManager::new(dir).unwrap();
        let mut edits = Vec::new();
        for name in ["a.rs", "b.rs"] {
            fs::write(dir.join(name), "old").unwrap();
            edits.push(FileEdit {
                file: name.into(),
                edits: vec![TextEdit {
                    range: SourceRange::from_offsets("old", 0, 3).unwrap(),
                    replacement: "new".to_owned(),
                    description: None,
                }],
            });
        }
        let change = manager
            .preview(&[Transformation::new(
                "test",
                Language::Rust,
                "update",
                "fixture",
                edits,
            )])
            .unwrap();
        (manager, change)
    }

    #[test]
    fn external_writer_at_exchange_is_preserved() {
        const NAME: &str = "tests::external_writer_at_exchange_is_preserved";
        if let Some(p) = std::env::var_os("ERGONDESU_TEST_RACER") {
            let path = PathBuf::from(p).with_extension("rs");
            let mut outsider = tempfile::NamedTempFile::new_in(path.parent().unwrap()).unwrap();
            outsider.write_all(b"third").unwrap();
            // An editor may rotate the original object and then publish a
            // new one even if the original denies write sharing.
            fs::rename(&path, path.with_extension("editor-saved")).unwrap();
            outsider.persist_noclobber(path).unwrap();
            return;
        }
        if let Some(p) = std::env::var_os("ERGONDESU_TEST_FINAL_RACE") {
            let path = PathBuf::from(p);
            let (manager, change) = two_files(path.parent().unwrap());
            let err = manager
                .apply(
                    &change,
                    "conflict",
                    VerificationResult::default(),
                    vec![],
                    ApplyOptions { force: true },
                )
                .unwrap_err();
            assert!(matches!(err, TransformError::StalePreview(_)), "{err}");
            assert_eq!(fs::read(&path).unwrap(), b"third");
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().canonicalize().unwrap().join("a.rs");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env("ERGONDESU_TEST_FINAL_RACE", &file)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(fs::read(file).unwrap(), b"third");
    }

    #[test]
    fn modified_preview_is_never_executed_even_with_force() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, mut change) = two_files(dir.path());
        change.files[0].after = "unreviewed".into();
        assert!(matches!(
            manager.apply(
                &change,
                "bad",
                VerificationResult::default(),
                vec![],
                ApplyOptions { force: true }
            ),
            Err(TransformError::CorruptTransaction(_))
        ));
        assert_eq!(fs::read_to_string(dir.path().join("a.rs")).unwrap(), "old");
        assert!(manager.history().unwrap().is_empty());
    }

    #[test]
    fn restart_recovery_refuses_foreign_changes_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, change) = two_files(dir.path());
        let record = manager
            .apply(
                &change,
                "fixture",
                VerificationResult::default(),
                vec![],
                ApplyOptions { force: true },
            )
            .unwrap();
        let path = manager.history_path(&record.id);
        let bytes = fs::read(&path).unwrap();
        fs::rename(&path, path.with_extension("pending")).unwrap();
        let b = dir.path().join("b.rs");
        fs::write(&b, "foreign").unwrap();
        let restarted = TransactionManager::new(dir.path()).unwrap();
        assert!(matches!(
            restarted.recover(&record.id),
            Err(TransformError::UndoConflict(_))
        ));
        assert_eq!(fs::read_to_string(&b).unwrap(), "foreign");
        assert_eq!(fs::read_to_string(dir.path().join("a.rs")).unwrap(), "new");
        fs::write(&b, "old").unwrap();
        for _ in 0..2 {
            restarted.recover(&record.id).unwrap();
        }
        assert_eq!(fs::read_to_string(dir.path().join("a.rs")).unwrap(), "old");
        assert_eq!(fs::read(path.with_extension("aborted")).unwrap(), bytes);
        fs::write(path.with_extension("aborted"), b"").unwrap();
        assert!(restarted.recover(&record.id).is_err());
        fs::write(path.with_extension("aborted"), &bytes).unwrap();
        fs::write(&b, "new").unwrap();
        assert!(restarted.recover(&record.id).is_err());
        assert_eq!(fs::read_to_string(&b).unwrap(), "new");
        fs::write(&b, "old").unwrap();
        let applied = manager
            .apply(
                &change,
                "retry",
                VerificationResult::default(),
                vec![],
                ApplyOptions { force: true },
            )
            .unwrap();
        let active = manager.history_path(&applied.id);
        let original = fs::read(&active).unwrap();
        manager.undo(&applied.id).unwrap();
        assert_eq!(
            fs::read(active.with_extension("revoked")).unwrap(),
            original
        );
        assert!(manager.history().unwrap().is_empty());
    }

    #[test]
    fn durable_operation_at_commit_boundaries() {
        const OP: &str = "ERGONDESU_TEST_OPERATION";
        const PRE: &str = "ERGONDESU_TEST_PRE_COMMIT";
        const POST: &str = "ERGONDESU_TEST_POST_COMMIT";
        if let Ok(id) = std::env::var(OP) {
            let root = std::env::var_os(PRE)
                .or_else(|| std::env::var_os(POST))
                .unwrap();
            let (manager, mut change) = two_files(Path::new(&root));
            change.patch.id = id.clone();
            manager
                .with_operation(id.parse().unwrap(), Uuid::new_v4())
                .apply(
                    &change,
                    "crash",
                    VerificationResult::default(),
                    vec![],
                    ApplyOptions { force: true },
                )
                .unwrap();
            panic!("crash point was not reached");
        }
        for (var, code, status) in [(PRE, 84, "pending"), (POST, 85, "committed")] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let op = Uuid::new_v4();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tests::durable_operation_at_commit_boundaries"])
                .env(var, &root)
                .env(OP, op.to_string())
                .spawn()
                .unwrap();
            let pid = child.id();
            assert_eq!(child.wait().unwrap().code(), Some(code));
            let manager = TransactionManager::new(&root).unwrap();
            let history = manager.operation_history(op).unwrap();
            assert_eq!(history.len(), 1);
            assert_eq!(history[0].status, status);
            assert_eq!(history[0].preview_id, op.to_string());
            let lock = root.join(".codeforge/workspace.lock");
            assert!(
                fs::read_to_string(&lock)
                    .unwrap()
                    .starts_with(&format!("{pid}-"))
            );
            fs::rename(lock, root.join("archived-lock")).unwrap();
            let id = &history[0].transaction_id;
            if var == PRE {
                manager.recover(id).unwrap();
                manager.recover(id).unwrap();
                assert_eq!(manager.operation_history(op).unwrap()[0].status, "aborted");
            } else {
                assert_eq!(fs::read(root.join("a.rs")).unwrap(), b"new");
                manager.undo(id).unwrap();
                let receipt = manager.history_path(id).with_extension("revocation");
                let stored = fs::read(&receipt).unwrap();
                fs::rename(&receipt, root.join("saved-receipt")).unwrap();
                assert!(manager.operation_history(op).unwrap()[0].receipt_pending);
                fs::write(root.join("a.rs"), "newer edit").unwrap();
                manager.recover(id).unwrap();
                assert_eq!(fs::read(root.join("a.rs")).unwrap(), b"newer edit");
                fs::write(root.join("a.rs"), "old").unwrap();
                assert_eq!(fs::read(&receipt).unwrap(), stored);
                assert!(!manager.operation_history(op).unwrap()[0].receipt_pending);
            }
            for file in ["a.rs", "b.rs"] {
                assert_eq!(fs::read(root.join(file)).unwrap(), b"old");
            }
        }
    }

    #[test]
    fn a_copied_receipt_cannot_change_another_workspace() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let (a, change) = two_files(source.path());
        let tx = a
            .apply(
                &change,
                "origin",
                VerificationResult::default(),
                vec![],
                ApplyOptions { force: true },
            )
            .unwrap();
        let b = TransactionManager::new(destination.path()).unwrap();
        fs::create_dir_all(b.history_dir()).unwrap();
        for name in ["a.rs", "b.rs"] {
            fs::write(destination.path().join(name), "new").unwrap();
        }
        let target = b.history_path(&tx.id);
        fs::copy(a.history_path(&tx.id), &target).unwrap();
        assert!(matches!(
            b.undo(&tx.id),
            Err(TransformError::CorruptTransaction(_))
        ));
        fs::rename(&target, target.with_extension("undoing")).unwrap();
        assert!(matches!(
            b.recover(&tx.id),
            Err(TransformError::CorruptTransaction(_))
        ));
        for name in ["a.rs", "b.rs"] {
            assert_eq!(fs::read(destination.path().join(name)).unwrap(), b"new");
        }
    }

    #[test]
    fn abrupt_exit_during_apply_requires_verified_lock_recovery() {
        const CHILD: &str = "ERGONDESU_TEST_INTERRUPTED_APPLY";
        if let Some(root) = std::env::var_os(CHILD) {
            let (manager, change) = two_files(Path::new(&root));
            manager
                .apply(
                    &change,
                    "interrupted",
                    VerificationResult::default(),
                    vec![],
                    ApplyOptions { force: true },
                )
                .unwrap();
            panic!("child should have stopped after the first replacement");
        }
        let dir = tempfile::tempdir().unwrap();
        let manager = TransactionManager::new(dir.path()).unwrap();
        let root = &manager.workspace_root;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::abrupt_exit_during_apply_requires_verified_lock_recovery",
            ])
            .env(CHILD, root)
            .spawn()
            .unwrap();
        let pid = child.id();
        assert_eq!(child.wait().unwrap().code(), Some(86));
        let lock = root.join(".codeforge/workspace.lock");
        let token = fs::read_to_string(&lock).unwrap();
        assert!(token.starts_with(&format!("{pid}-")));
        let pending = fs::read_dir(manager.history_dir())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|ext| ext == "pending"))
            .unwrap();
        let id = pending.file_stem().unwrap().to_str().unwrap();
        let bytes = fs::read(&pending).unwrap();
        assert!(manager.recover(id).is_err());
        assert_eq!(fs::read_to_string(root.join("a.rs")).unwrap(), "new");
        assert_eq!(fs::read_to_string(root.join("b.rs")).unwrap(), "old");
        // Exclusive disposable fixture, exact child reaped above. Preserve the lock.
        let archived = dir.path().join("old-lock");
        fs::rename(&lock, &archived).unwrap();
        assert_eq!(fs::read_to_string(&archived).unwrap(), token);
        for _ in 0..2 {
            manager.recover(id).unwrap();
            for file in ["a.rs", "b.rs"] {
                assert_eq!(fs::read_to_string(root.join(file)).unwrap(), "old");
            }
            assert_eq!(fs::read(pending.with_extension("aborted")).unwrap(), bytes);
        }
    }

    #[test]
    fn independent_process_cannot_enter_locked_workspace() {
        const CHILD: &str = "ERGONDESU_LOCK_TEST_ROOT";
        if let Some(root) = std::env::var_os(CHILD) {
            let other = TransactionManager::new(root).unwrap();
            assert!(acquire_lock(&other.root).is_err());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let manager = TransactionManager::new(dir.path()).unwrap();
        let holder = acquire_lock(&manager.root).unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::independent_process_cannot_enter_locked_workspace",
            ])
            .env(CHILD, dir.path())
            .output()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed")
        );
        drop(holder);
        assert!(acquire_lock(&manager.root).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn junction_cannot_redirect_lock_or_history() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let link = dir.path().join(".codeforge");
        let status = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&link)
            .arg(elsewhere.path())
            .status()
            .unwrap();
        assert!(status.success());
        let manager = TransactionManager::new(dir.path()).unwrap();
        assert!(acquire_lock(&manager.root).is_err());
        assert!(manager.history().is_err());
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        fs::remove_dir(link).unwrap();
    }

    const TIMESTAMP_HISTORY_JSON: &str = concat!(
        r#"{"id":"00000000-0000-4000-8000-000000000001","created_at":"2026-12-16T12:34:56.123456789Z","title":"timestamp fixture","#,
        r#""patch":{"id":"patch-fixed","transformation_ids":[],"files":[],"additions":0,"deletions":0},"#,
        r#""verification":{"syntax":{"status":"not_run"},"typecheck":{"status":"not_run"},"build":{"status":"not_run"},"#,
        r#""tests":{"status":"not_run"},"fuzz":{"status":"not_run"},"differential":{"status":"not_run"},"#,
        r#""equivalence":{"status":"not_run"},"benchmark":{"status":"not_run"}},"benchmarks":[{"metric":"elapsed","#,
        r#""before":{"unit":"ms","samples":[1.0],"mean":1.0,"median":1.0,"variance":0.0,"stddev":0.0,"p95":1.0,"min":1.0,"max":1.0},"#,
        r#""after":{"unit":"ms","samples":[1.0],"mean":1.0,"median":1.0,"variance":0.0,"stddev":0.0,"p95":1.0,"min":1.0,"max":1.0},"#,
        r#""delta_percent":0.0,"warmup":1,"samples":5,"command":null,"environment":{},"timestamp":"2026-12-16T12:34:56.120Z"}],"files":[]}"#,
    );
    const TIMESTAMP_HISTORY_SHA256: &str =
        "23f13b88b6b615c7365f986de95b80d98844104c53376897a10e6afe43150b70";

    #[test]
    fn history_timestamp_canonical_bytes_and_integrity_are_stable() {
        let mut record: StoredTransactionRecord =
            serde_json::from_str(TIMESTAMP_HISTORY_JSON).expect("fixture");
        assert_eq!(
            serde_json::to_string(&record).expect("canonical"),
            TIMESTAMP_HISTORY_JSON
        );
        assert_eq!(
            integrity_of(&record).expect("integrity"),
            TIMESTAMP_HISTORY_SHA256
        );
        record.integrity = Some(TIMESTAMP_HISTORY_SHA256.to_owned());
        assert_eq!(
            integrity_of(&record).expect("integrity"),
            TIMESTAMP_HISTORY_SHA256
        );
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = TransactionManager::new(temp.path()).expect("manager");
        manager.write_history(&record).expect("write");
        let path = manager.history_path(&record.id);
        let bytes = fs::read(&path).expect("stored bytes");
        assert_eq!(
            bytes,
            serde_json::to_vec_pretty(&record).expect("stored json")
        );
        let loaded = manager.load_history(&record.id).expect("load");
        assert_eq!(loaded.integrity, record.integrity);
        assert_eq!(loaded.created_at, record.created_at);
        assert_eq!(
            loaded.benchmarks[0].timestamp,
            record.benchmarks[0].timestamp
        );
        let verified = manager.verified_history().expect("verified history");
        assert_eq!(verified.len(), 1);
        assert_eq!(verified[0].integrity, record.integrity);
        assert_eq!(
            serde_json::to_vec(&verified[0]).expect("verified json"),
            serde_json::to_vec(&loaded).expect("loaded json")
        );
        let public = manager.history().expect("public history");
        assert_eq!(public.len(), 1);
        assert_eq!(
            serde_json::to_string(&public[0]).expect("public json"),
            TIMESTAMP_HISTORY_JSON
        );
        assert_eq!(fs::read(&path).expect("unchanged history"), bytes);
    }

    #[test]
    fn history_timestamp_equivalent_spellings_preserve_integrity() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = TransactionManager::new(temp.path()).expect("manager");
        fs::create_dir_all(manager.history_dir()).expect("history");
        let mut value: serde_json::Value =
            serde_json::from_str(TIMESTAMP_HISTORY_JSON).expect("fixture");
        value["integrity"] = serde_json::json!(TIMESTAMP_HISTORY_SHA256);
        let id = value["id"].as_str().expect("id").to_owned();
        for timestamp in [
            "2026-12-16T12:34:56.123456789+00:00",
            "2026-12-16T20:34:56.123456789+08:00",
            "2026-12-16T07:34:56.123456789-05:00",
        ] {
            value["created_at"] = serde_json::json!(timestamp);
            value["benchmarks"][0]["timestamp"] = serde_json::json!("2026-12-16T12:34:56.12Z");
            let path = manager.history_path(&id);
            let bytes = serde_json::to_vec(&value).expect("json");
            fs::write(&path, &bytes).expect("write");
            let record = manager.load_history(&id).expect("equivalent instant");
            assert_eq!(
                integrity_of(&record).expect("integrity"),
                TIMESTAMP_HISTORY_SHA256
            );
            let verified = manager.verified_history().expect("verified history");
            assert_eq!(verified.len(), 1);
            assert_eq!(verified[0].created_at, record.created_at);
            assert_eq!(
                verified[0].integrity.as_deref(),
                Some(TIMESTAMP_HISTORY_SHA256)
            );
            let public = manager.history().expect("public history");
            assert_eq!(public.len(), 1);
            assert_eq!(
                serde_json::to_string(&public[0]).expect("public json"),
                TIMESTAMP_HISTORY_JSON
            );
            assert_eq!(fs::read(&path).expect("unchanged legacy bytes"), bytes);
        }
        let sentinel = temp.path().join("untouched.txt");
        fs::write(&sentinel, b"unchanged").expect("sentinel");
        for field in ["created_at", "benchmark"] {
            let mut tampered = value.clone();
            if field == "created_at" {
                tampered["created_at"] = serde_json::json!("2026-12-16T12:34:56.123456790Z");
            } else {
                tampered["benchmarks"][0]["timestamp"] =
                    serde_json::json!("2026-12-16T12:34:56.120000001Z");
            }
            let path = manager.history_path(&id);
            let bytes = serde_json::to_vec(&tampered).expect("json");
            fs::write(&path, &bytes).expect("tamper");
            assert!(matches!(
                manager.load_history(&id),
                Err(TransformError::CorruptTransaction(_))
            ));
            assert!(matches!(
                manager.undo(&id),
                Err(TransformError::CorruptTransaction(_))
            ));
            assert!(manager.verified_history().expect("history").is_empty());
            assert!(manager.history().expect("public history").is_empty());
            assert_eq!(fs::read(&sentinel).expect("sentinel"), b"unchanged");
            assert_eq!(fs::read(&path).expect("unchanged tampered history"), bytes);
        }
    }

    #[test]
    fn legacy_history_timestamps_remain_unverified_and_sort_by_nanoseconds() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = TransactionManager::new(temp.path()).expect("manager");
        let earlier: StoredTransactionRecord =
            serde_json::from_str(TIMESTAMP_HISTORY_JSON).expect("fixture");
        let mut later = earlier.clone();
        later.id = "00000000-0000-4000-8000-000000000002".to_owned();
        later.created_at = "2026-12-16T12:34:56.123456790Z".parse().expect("timestamp");
        manager.write_history(&later).expect("later");
        let earlier_path = manager.history_path(&earlier.id);
        fs::write(&earlier_path, TIMESTAMP_HISTORY_JSON).expect("legacy fixture");
        let later_path = manager.history_path(&later.id);
        let later_bytes = fs::read(&later_path).expect("stored legacy bytes");
        let loaded = manager.load_history(&earlier.id).expect("legacy");
        assert!(loaded.integrity.is_none());
        assert!(matches!(
            manager.undo(&earlier.id),
            Err(TransformError::CorruptTransaction(_))
        ));
        assert_eq!(loaded.created_at, earlier.created_at);
        assert_eq!(
            serde_json::to_string(&loaded).expect("loaded legacy json"),
            TIMESTAMP_HISTORY_JSON
        );
        let history = manager.verified_history().expect("history");
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].id, later.id);
        assert_eq!(history[1].id, earlier.id);
        assert_eq!(history[0].created_at, later.created_at);
        assert_eq!(history[1].created_at, earlier.created_at);
        assert!(history.iter().all(|record| record.integrity.is_none()));
        let public = manager.history().expect("public history");
        assert_eq!(public.len(), 2);
        assert_eq!(public[0].id, later.id);
        assert_eq!(public[1].id, earlier.id);
        assert_eq!(public[0].created_at, later.created_at);
        assert_eq!(
            serde_json::to_string(&public[1]).expect("public legacy json"),
            TIMESTAMP_HISTORY_JSON
        );
        assert_eq!(
            fs::read(&earlier_path).expect("unchanged legacy fixture"),
            TIMESTAMP_HISTORY_JSON.as_bytes()
        );
        assert_eq!(
            fs::read(&later_path).expect("unchanged stored legacy"),
            later_bytes
        );
    }

    #[test]
    fn history_timestamp_rejects_missing_null_and_invalid_created_at_without_rewriting() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = TransactionManager::new(temp.path()).expect("manager");
        fs::create_dir_all(manager.history_dir()).expect("history");
        let sentinel = temp.path().join("untouched.txt");
        fs::write(&sentinel, b"unchanged").expect("sentinel");
        for created_at in [
            None,
            Some(serde_json::Value::Null),
            Some(serde_json::json!(false)),
            Some(serde_json::json!(123)),
            Some(serde_json::json!("invalid")),
            Some(serde_json::json!("2026-02-30T12:34:56Z")),
        ] {
            let mut value: serde_json::Value =
                serde_json::from_str(TIMESTAMP_HISTORY_JSON).expect("fixture");
            value["integrity"] = serde_json::json!(TIMESTAMP_HISTORY_SHA256);
            match created_at {
                Some(timestamp) => value["created_at"] = timestamp,
                None => {
                    value.as_object_mut().expect("object").remove("created_at");
                }
            }
            let id = value["id"].as_str().expect("id");
            let path = manager.history_path(id);
            let bytes = serde_json::to_vec(&value).expect("json");
            assert!(serde_json::from_slice::<StoredTransactionRecord>(&bytes).is_err());
            assert!(
                serde_json::from_slice::<codeforge_protocol::TransactionRecord>(&bytes).is_err()
            );
            fs::write(&path, &bytes).expect("invalid history");
            assert!(matches!(
                manager.load_history(id),
                Err(TransformError::Json(_))
            ));
            assert!(matches!(manager.undo(id), Err(TransformError::Json(_))));
            assert!(
                manager
                    .verified_history()
                    .expect("verified history")
                    .is_empty()
            );
            assert!(manager.history().expect("public history").is_empty());
            assert_eq!(fs::read(&path).expect("unchanged invalid history"), bytes);
            assert_eq!(fs::read(&sentinel).expect("sentinel"), b"unchanged");
        }
    }

    #[test]
    fn apply_and_undo_restore_original() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("example.py");
        fs::write(&file, "if value == None:\n    pass\n").expect("write");
        let range =
            SourceRange::from_offsets("if value == None:\n    pass\n", 3, 16).expect("range");
        let transformation = Transformation::new(
            "test",
            Language::Python,
            "Use is None",
            "Python identity comparison",
            vec![FileEdit {
                file: PathBuf::from("example.py"),
                edits: vec![TextEdit {
                    range,
                    replacement: "value is None".to_owned(),
                    description: None,
                }],
            }],
        );
        let manager = TransactionManager::new(temp.path()).expect("manager");
        let prepared = manager.preview(&[transformation]).expect("preview");
        let verification = VerificationResult {
            syntax: codeforge_protocol::VerificationCheck::passed("ok", 1),
            build: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
            tests: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
            ..VerificationResult::default()
        };
        let transaction = manager
            .apply(
                &prepared,
                "test",
                verification,
                Vec::new(),
                ApplyOptions::default(),
            )
            .expect("apply");
        assert_eq!(
            fs::read_to_string(&file).expect("read"),
            "if value is None:\n    pass\n"
        );
        let path = manager.history_path(&transaction.id);
        let bytes = fs::read(&path).expect("stored history");
        let stored = manager.load_history(&transaction.id).expect("load");
        assert_eq!(stored.created_at, transaction.created_at);
        assert_eq!(
            stored.integrity,
            Some(integrity_of(&stored).expect("integrity"))
        );
        let verified = manager.verified_history().expect("verified history");
        assert_eq!(verified.len(), 1);
        assert_eq!(verified[0].created_at, transaction.created_at);
        assert_eq!(verified[0].integrity, stored.integrity);
        let public = manager.history().expect("public history");
        assert_eq!(public.len(), 1);
        assert_eq!(
            serde_json::to_vec(&public[0]).expect("public json"),
            serde_json::to_vec(&transaction).expect("apply json")
        );
        assert!(
            serde_json::to_value(&public[0])
                .expect("public value")
                .get("integrity")
                .is_none()
        );
        assert_eq!(fs::read(&path).expect("unchanged stored history"), bytes);
        manager.undo(&transaction.id).expect("undo");
        assert_eq!(
            fs::read_to_string(&file).expect("read"),
            "if value == None:\n    pass\n"
        );
        let _ = (
            Severity::Warning,
            DiagnosticCategory::Correctness,
            Confidence::High,
        );
    }

    #[test]
    fn undo_rejects_path_traversal_transaction_id() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = TransactionManager::new(temp.path()).expect("manager");
        let error = manager
            .undo("../../outside-direc")
            .expect_err("transaction id must be validated before path use");
        assert!(matches!(
            error.failure(),
            Some(crate::TransformFailure::InvalidTransactionId(_))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn preview_rejects_reserved_device_name_on_windows() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("workspace");
        fs::create_dir_all(&root).expect("root");
        // "CON.txt" cannot be created on Windows; the boundary check must reject
        // the requested path in preview before any filesystem touch.
        let source = "if value == None:\n    pass\n";
        let range = SourceRange::from_offsets(source, 3, 16).expect("range");
        let transformation = Transformation::new(
            "test",
            Language::Python,
            "Use is None",
            "Python identity comparison",
            vec![FileEdit {
                file: PathBuf::from("CON.txt"),
                edits: vec![TextEdit {
                    range,
                    replacement: "value is None".to_owned(),
                    description: None,
                }],
            }],
        );
        let manager = TransactionManager::new(&root).expect("manager");
        let error = manager
            .preview(&[transformation])
            .expect_err("reserved device name must be rejected on Windows");
        assert!(matches!(
            error.failure(),
            Some(crate::TransformFailure::ReservedDeviceName { .. })
        ));
    }

    #[test]
    fn undo_rejects_history_pointing_outside_workspace() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("workspace");
        fs::create_dir_all(&root).expect("root");
        let file = root.join("example.py");
        fs::write(&file, "if value == None:\n    pass\n").expect("write");
        let range =
            SourceRange::from_offsets("if value == None:\n    pass\n", 3, 16).expect("range");
        let transformation = Transformation::new(
            "test",
            Language::Python,
            "Use is None",
            "Python identity comparison",
            vec![FileEdit {
                file: PathBuf::from("example.py"),
                edits: vec![TextEdit {
                    range,
                    replacement: "value is None".to_owned(),
                    description: None,
                }],
            }],
        );
        let manager = TransactionManager::new(&root).expect("manager");
        let prepared = manager.preview(&[transformation]).expect("preview");
        let verification = VerificationResult {
            syntax: codeforge_protocol::VerificationCheck::passed("ok", 1),
            build: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
            tests: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
            ..VerificationResult::default()
        };
        let transaction = manager
            .apply(
                &prepared,
                "test",
                verification,
                Vec::new(),
                ApplyOptions::default(),
            )
            .expect("apply");
        let history_path = manager.history_path(&transaction.id);
        let mut record: StoredTransactionRecord =
            serde_json::from_slice(&fs::read(&history_path).expect("history")).expect("json");
        record.files[0].path = PathBuf::from("../../outside.txt");
        // The path-boundary check is defense in depth: it must still refuse the
        // escape even when an attacker recomputes the integrity hash.
        record.integrity = Some(integrity_of(&record).expect("hash"));
        fs::write(
            &history_path,
            serde_json::to_vec_pretty(&record).expect("serialize"),
        )
        .expect("tamper");
        fs::write(temp.path().join("outside.txt"), "outside").expect("outside file");
        let error = manager
            .undo(&transaction.id)
            .expect_err("undo must refuse a history record pointing outside the workspace");
        assert!(matches!(error, TransformError::OutsideWorkspace(_)));
        assert!(history_path.exists(), "history must not be consumed");
    }

    #[test]
    fn undo_rejects_tampered_history_content() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("example.py");
        fs::write(&file, "if value == None:\n    pass\n").expect("write");
        let range =
            SourceRange::from_offsets("if value == None:\n    pass\n", 3, 16).expect("range");
        let transformation = Transformation::new(
            "test",
            Language::Python,
            "Use is None",
            "Python identity comparison",
            vec![FileEdit {
                file: PathBuf::from("example.py"),
                edits: vec![TextEdit {
                    range,
                    replacement: "value is None".to_owned(),
                    description: None,
                }],
            }],
        );
        let manager = TransactionManager::new(temp.path()).expect("manager");
        let prepared = manager.preview(&[transformation]).expect("preview");
        let verification = VerificationResult {
            syntax: codeforge_protocol::VerificationCheck::passed("ok", 1),
            build: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
            tests: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
            ..VerificationResult::default()
        };
        let transaction = manager
            .apply(
                &prepared,
                "test",
                verification,
                Vec::new(),
                ApplyOptions::default(),
            )
            .expect("apply");
        let history_path = manager.history_path(&transaction.id);
        let mut record: StoredTransactionRecord =
            serde_json::from_slice(&fs::read(&history_path).expect("history")).expect("json");
        record.files[0].before = "tampered content\n".to_owned();
        fs::write(
            &history_path,
            serde_json::to_vec_pretty(&record).expect("serialize"),
        )
        .expect("tamper");
        assert!(matches!(
            manager.undo(&transaction.id),
            Err(TransformError::CorruptTransaction(_))
        ));
        assert!(history_path.exists(), "history must not be consumed");
    }

    #[test]
    fn workspace_lock_excludes_concurrent_holders_and_releases() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = TransactionManager::new(temp.path()).expect("manager");
        let lock = acquire_lock(&manager.root).expect("first lock");
        assert!(matches!(
            acquire_lock(&manager.root),
            Err(ref err) if matches!(err.failure(), Some(TransformFailure::WorkspaceBusy(_)))
        ));
        drop(lock);
        acquire_lock(&manager.root).expect("re-acquire after release");
    }

    #[test]
    fn apply_refuses_a_workspace_already_locked() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("example.py");
        fs::write(&file, "value = 1\n").expect("write");
        let range = SourceRange::from_offsets("value = 1\n", 0, 7).expect("range");
        let transformation = Transformation::new(
            "test",
            Language::Python,
            "rename",
            "rename",
            vec![FileEdit {
                file: PathBuf::from("example.py"),
                edits: vec![TextEdit {
                    range,
                    replacement: "value = 2".to_owned(),
                    description: None,
                }],
            }],
        );
        let manager = TransactionManager::new(temp.path()).expect("manager");
        let prepared = manager.preview(&[transformation]).expect("preview");
        let lock = acquire_lock(&manager.root).expect("lock");
        let verification = VerificationResult {
            syntax: codeforge_protocol::VerificationCheck::passed("ok", 1),
            build: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
            tests: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
            ..VerificationResult::default()
        };
        let error = manager
            .apply(
                &prepared,
                "rename",
                verification,
                Vec::new(),
                ApplyOptions::default(),
            )
            .expect_err("apply must refuse a busy workspace");
        assert!(matches!(
            error.failure(),
            Some(crate::TransformFailure::WorkspaceBusy(_))
        ));
        drop(lock);
        manager
            .apply(
                &prepared,
                "rename",
                VerificationResult {
                    syntax: codeforge_protocol::VerificationCheck::passed("ok", 1),
                    build: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
                    tests: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
                    ..VerificationResult::default()
                },
                Vec::new(),
                ApplyOptions::default(),
            )
            .expect("apply after release");
    }

    #[test]
    fn apply_rolls_back_preceding_files_when_later_write_fails() {
        let temp = tempfile::tempdir().expect("tempdir");
        let a = temp.path().join("a.py");
        let b = temp.path().join("b.py");
        fs::write(&a, "x = 1\n").expect("write a");
        fs::write(&b, "y = 2\n").expect("write b");
        let ta = Transformation::new(
            "test",
            Language::Python,
            "a",
            "a",
            vec![FileEdit {
                file: a.clone(),
                edits: vec![TextEdit {
                    range: SourceRange::from_offsets("x = 1\n", 0, 5).expect("range a"),
                    replacement: "x = 11".to_owned(),
                    description: None,
                }],
            }],
        );
        let tb = Transformation::new(
            "test",
            Language::Python,
            "b",
            "b",
            vec![FileEdit {
                file: b.clone(),
                edits: vec![TextEdit {
                    range: SourceRange::from_offsets("y = 2\n", 0, 5).expect("range b"),
                    replacement: "y = 22".to_owned(),
                    description: None,
                }],
            }],
        );
        let manager = TransactionManager::new(temp.path()).expect("manager");
        let prepared = manager.preview(&[ta, tb]).expect("preview");
        fs::remove_file(&b).expect("remove b");
        fs::create_dir(&b).expect("replace b with a directory");
        let verification = VerificationResult {
            syntax: codeforge_protocol::VerificationCheck::passed("ok", 1),
            build: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
            tests: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
            ..VerificationResult::default()
        };
        let error = manager
            .apply(
                &prepared,
                "test",
                verification,
                Vec::new(),
                ApplyOptions::default(),
            )
            .expect_err("apply must fail on the sabotaged second write");
        assert!(matches!(error, TransformError::Io(_)));
        assert_eq!(fs::read_to_string(&a).expect("read a"), "x = 1\n");
        let history_dir = manager.history_dir();
        if history_dir.exists() {
            let leftovers = fs::read_dir(&history_dir)
                .expect("history dir")
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().and_then(|v| v.to_str()) == Some("json"))
                .count();
            assert_eq!(
                leftovers, 0,
                "history must not retain a rolled-back transaction"
            );
        }
    }

    #[test]
    fn apply_refuses_to_touch_disk_when_cancellation_is_already_fired() {
        let temp = tempfile::tempdir().expect("tempdir");
        let a = temp.path().join("a.py");
        fs::write(&a, "x = 1\n").expect("write a");
        let ta = Transformation::new(
            "test",
            Language::Python,
            "a",
            "a",
            vec![FileEdit {
                file: a.clone(),
                edits: vec![TextEdit {
                    range: SourceRange::from_offsets("x = 1\n", 0, 5).expect("range a"),
                    replacement: "x = 11".to_owned(),
                    description: None,
                }],
            }],
        );
        let manager = TransactionManager::new(temp.path()).expect("manager");
        let prepared = manager.preview(&[ta]).expect("preview");
        let verification = VerificationResult {
            syntax: codeforge_protocol::VerificationCheck::passed("ok", 1),
            build: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
            tests: codeforge_protocol::VerificationCheck::skipped("single-fix apply"),
            ..VerificationResult::default()
        };
        let token = codeforge_protocol::CancellationToken::new();
        token.cancel();
        let error = manager
            .apply_with_cancellation(
                &prepared,
                "cancelled",
                verification,
                Vec::new(),
                ApplyOptions { force: false },
                Some(token),
            )
            .expect_err("a fired token must short-circuit apply");
        assert!(
            matches!(error.failure(), Some(crate::TransformFailure::Cancelled(0))),
            "expected Cancelled(0), got {error:?}"
        );
        assert_eq!(
            fs::read_to_string(&a).expect("read a"),
            "x = 1\n",
            "no bytes may be written once the token has fired"
        );
        let history_dir = manager.history_dir();
        if history_dir.exists() {
            let leftovers = fs::read_dir(&history_dir)
                .expect("history dir")
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().and_then(|v| v.to_str()) == Some("json"))
                .count();
            assert_eq!(
                leftovers, 0,
                "history must not retain a cancelled transaction"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn preview_rejects_symlink_escape() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("workspace");
        fs::create_dir_all(&root).expect("root");
        let outside = temp.path().join("escape.py");
        fs::write(&outside, "secret = 1\n").expect("outside");
        symlink(&outside, root.join("escape.py")).expect("symlink");
        let manager = TransactionManager::new(&root).expect("manager");
        let transformation = Transformation::new(
            "test",
            Language::Python,
            "escape",
            "escape",
            vec![FileEdit {
                file: PathBuf::from("escape.py"),
                edits: vec![],
            }],
        );
        let error = manager
            .preview(&[transformation])
            .expect_err("symlink escape must be rejected at preview");
        assert!(matches!(error, TransformError::OutsideWorkspace(_)));
    }
}
