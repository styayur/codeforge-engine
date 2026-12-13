//! Preview-first transactional editing, unified patch generation, and persistent undo.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use codeforge_protocol::{
    BenchmarkResult, CancellationToken, FilePatch, Patch, TextEdit, TransactionFile,
    TransactionRecord, Transformation, VerificationResult,
};
use sha2::{Digest, Sha256};
use similar::{ChangeTag, TextDiff};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum TransformError {
    #[error("workspace path does not exist: {0}")]
    MissingWorkspace(PathBuf),
    #[error("edit target is outside the workspace: {0}")]
    OutsideWorkspace(PathBuf),
    #[error("edit target uses a Windows reserved device name ({name}): {path:?}")]
    ReservedDeviceName { name: String, path: PathBuf },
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
    #[error("invalid transaction id: {0}")]
    InvalidTransactionId(String),
    #[error("transaction cannot be undone because workspace files changed: {0}")]
    UndoConflict(PathBuf),
    #[error("transaction data is corrupt: {0}")]
    CorruptTransaction(String),
    #[error("workspace is busy with another transaction: {0}")]
    WorkspaceBusy(PathBuf),
    #[error("apply was cancelled after touching {0} file(s)")]
    Cancelled(usize),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone)]
pub struct PreparedFile {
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
    pub cancellation: Option<CancellationToken>,
}

#[derive(Debug, Clone)]
pub struct TransactionManager {
    workspace_root: PathBuf,
}

impl TransactionManager {
    pub fn new(workspace_root: impl AsRef<Path>) -> Result<Self, TransformError> {
        let root = workspace_root.as_ref();
        if !root.is_dir() {
            return Err(TransformError::MissingWorkspace(root.to_path_buf()));
        }
        Ok(Self {
            workspace_root: root.canonicalize()?,
        })
    }

    pub fn preview(
        &self,
        transformations: &[Transformation],
    ) -> Result<PreparedChange, TransformError> {
        let mut grouped = BTreeMap::<PathBuf, Vec<TextEdit>>::new();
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
            validate_edits(&path, &edits)?;
            let before = fs::read_to_string(&path)?;
            let after = apply_edits(&path, &before, &edits)?;
            let before_hash = hash_text(&before);
            let after_hash = hash_text(&after);
            let diff = TextDiff::from_lines(&before, &after);
            let mut additions = 0usize;
            let mut deletions = 0usize;
            for change in diff.iter_all_changes() {
                match change.tag() {
                    ChangeTag::Insert => additions += 1,
                    ChangeTag::Delete => deletions += 1,
                    ChangeTag::Equal => {}
                }
            }
            let relative_path = relative_to(&self.workspace_root, &path);
            let unified_diff = diff
                .unified_diff()
                .header(
                    &format!("a/{}", relative_path.to_string_lossy().replace('\\', "/")),
                    &format!("b/{}", relative_path.to_string_lossy().replace('\\', "/")),
                )
                .to_string();
            file_patches.push(FilePatch {
                file: relative_path.clone(),
                before_hash: before_hash.clone(),
                after_hash: after_hash.clone(),
                additions,
                deletions,
                unified_diff,
            });
            prepared_files.push(PreparedFile {
                path,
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
    ) -> Result<TransactionRecord, TransformError> {
        if options
            .cancellation
            .as_ref()
            .is_some_and(|t| t.is_cancelled())
        {
            return Err(TransformError::Cancelled(0));
        }
        if !options.force && !verification.accepted() {
            return Err(TransformError::VerificationRejected);
        }

        let _lock = WorkspaceLock::acquire(&self.workspace_root)?;

        for file in &prepared.files {
            let current = fs::read_to_string(&file.path)?;
            if hash_text(&current) != file.before_hash {
                return Err(TransformError::StalePreview(file.relative_path.clone()));
            }
        }

        let mut transaction = TransactionRecord {
            id: Uuid::new_v4().to_string(),
            created_at: Utc::now(),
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

        if options
            .cancellation
            .as_ref()
            .is_some_and(|t| t.is_cancelled())
        {
            // CN-02: history is a side effect too; skip the write entirely.
            return Err(TransformError::Cancelled(0));
        }
        self.write_history(&transaction)?;
        let mut written = Vec::<PathBuf>::new();
        for file in &prepared.files {
            if options
                .cancellation
                .as_ref()
                .is_some_and(|t| t.is_cancelled())
            {
                // CN-02: no further writes after the token fires. Roll the
                // files we already touched back to their pre-apply bytes and
                // drop the history record so `undo` never sees a half-run.
                self.rollback(&transaction.id, prepared, &written);
                return Err(TransformError::Cancelled(written.len()));
            }
            if let Err(error) = fs::write(&file.path, &file.after) {
                self.rollback(&transaction.id, prepared, &written);
                return Err(error.into());
            }
            written.push(file.path.clone());
        }
        if options
            .cancellation
            .as_ref()
            .is_some_and(|t| t.is_cancelled())
        {
            self.rollback(&transaction.id, prepared, &written);
            return Err(TransformError::Cancelled(written.len()));
        }
        Ok(transaction)
    }

    fn rollback(&self, transaction_id: &str, prepared: &PreparedChange, written: &[PathBuf]) {
        for written_path in written.iter().rev() {
            let Some(original) = prepared
                .files
                .iter()
                .find(|candidate| candidate.path == *written_path)
            else {
                continue;
            };
            // Only roll back files still carrying our written content; never
            // clobber a concurrent edit made after our write.
            if fs::read_to_string(written_path)
                .is_ok_and(|current| hash_text(&current) == original.after_hash)
            {
                let _ = fs::write(written_path, &original.before);
            }
        }
        let _ = fs::remove_file(self.history_path(transaction_id));
    }

    pub fn undo(&self, transaction_id: &str) -> Result<TransactionRecord, TransformError> {
        let _lock = WorkspaceLock::acquire(&self.workspace_root)?;
        let transaction = self.load_history(transaction_id)?;
        let mut targets = Vec::<(PathBuf, TransactionFile)>::new();
        for file in &transaction.files {
            let path = self.resolve_and_validate(&file.path)?;
            let current = fs::read_to_string(&path)?;
            if hash_text(&current) != file.after_hash {
                return Err(TransformError::UndoConflict(file.path.clone()));
            }
            targets.push((path, file.clone()));
        }
        let mut restored = Vec::<PathBuf>::new();
        for (path, file) in &targets {
            if let Err(error) = fs::write(path, &file.before) {
                for (target_path, target_file) in targets.iter().rev() {
                    if restored.contains(target_path) {
                        let _ = fs::write(target_path, &target_file.after);
                    }
                }
                return Err(error.into());
            }
            restored.push(path.clone());
        }
        fs::remove_file(self.history_path(transaction_id))?;
        Ok(transaction)
    }

    pub fn history(&self) -> Result<Vec<TransactionRecord>, TransformError> {
        let directory = self.history_dir();
        if !directory.exists() {
            return Ok(Vec::new());
        }
        let mut records = Vec::new();
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            match serde_json::from_str::<TransactionRecord>(&fs::read_to_string(entry.path())?) {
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

    fn resolve_and_validate(&self, path: &Path) -> Result<PathBuf, TransformError> {
        #[cfg(windows)]
        {
            if let Some(name) = codeforge_protocol::path::windows_reserved_device_name(path) {
                return Err(TransformError::ReservedDeviceName {
                    name,
                    path: path.to_path_buf(),
                });
            }
        }
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.workspace_root.join(path)
        };
        let canonical = candidate
            .canonicalize()
            .map_err(|_| TransformError::OutsideWorkspace(candidate.to_path_buf()))?;
        if !path_starts_with(&self.workspace_root, &canonical) {
            return Err(TransformError::OutsideWorkspace(candidate));
        }
        Ok(canonical)
    }

    fn write_history(&self, transaction: &TransactionRecord) -> Result<(), TransformError> {
        fs::create_dir_all(self.history_dir())?;
        let path = self.history_path(&transaction.id);
        let temporary = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(transaction)?;
        {
            let mut file = fs::File::create(&temporary)?;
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
        fs::rename(&temporary, &path)?;
        #[cfg(unix)]
        if let Some(parent) = path.parent()
            && let Ok(directory) = fs::File::open(parent)
        {
            let _ = directory.sync_all();
        }
        Ok(())
    }

    fn load_history(&self, transaction_id: &str) -> Result<TransactionRecord, TransformError> {
        if !valid_transaction_id(transaction_id) {
            return Err(TransformError::InvalidTransactionId(
                transaction_id.to_owned(),
            ));
        }
        let path = self.history_path(transaction_id);
        if !path.exists() {
            return Err(TransformError::TransactionNotFound(
                transaction_id.to_owned(),
            ));
        }
        let record: TransactionRecord = serde_json::from_slice(&fs::read(path)?)?;
        if record.id != transaction_id {
            return Err(TransformError::CorruptTransaction(
                transaction_id.to_owned(),
            ));
        }
        self.verify_integrity(&record)?;
        Ok(record)
    }

    fn verify_integrity(&self, record: &TransactionRecord) -> Result<(), TransformError> {
        if let Some(expected) = &record.integrity
            && integrity_of(record)? != *expected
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
struct WorkspaceLock {
    path: PathBuf,
    token: String,
}

impl WorkspaceLock {
    fn acquire(workspace_root: &Path) -> Result<Self, TransformError> {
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
                return Err(TransformError::WorkspaceBusy(path));
            }
            Err(error) => return Err(error.into()),
        }
        Ok(Self { path, token })
    }
}

impl Drop for WorkspaceLock {
    fn drop(&mut self) {
        if fs::read_to_string(&self.path).is_ok_and(|content| content == self.token) {
            let _ = fs::remove_file(&self.path);
        }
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

fn hash_text(source: &str) -> String {
    let digest = Sha256::digest(source.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn integrity_of(record: &TransactionRecord) -> Result<String, serde_json::Error> {
    let mut canonical = record.clone();
    canonical.integrity = None;
    let bytes = serde_json::to_vec(&canonical)?;
    let digest = Sha256::digest(&bytes);
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn valid_transaction_id(id: &str) -> bool {
    id.len() == 36
        && id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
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

fn path_starts_with(root: &Path, path: &Path) -> bool {
    let mut path_components = path.components();
    for root_comp in root.components() {
        match path_components.next() {
            Some(path_comp) if component_eq(root_comp.as_os_str(), path_comp.as_os_str()) => {}
            _ => return false,
        }
    }
    true
}

fn relative_to(root: &Path, path: &Path) -> PathBuf {
    let mut path_components = path.components();
    for root_comp in root.components() {
        match path_components.next() {
            Some(path_comp) if component_eq(root_comp.as_os_str(), path_comp.as_os_str()) => {}
            _ => return path.to_path_buf(),
        }
    }
    path_components.as_path().to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeforge_protocol::{
        Confidence, DiagnosticCategory, FileEdit, Language, Severity, SourceRange,
    };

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
        assert!(matches!(error, TransformError::InvalidTransactionId(_)));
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
        assert!(matches!(error, TransformError::ReservedDeviceName { .. }));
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
        let mut record: TransactionRecord =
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
        let mut record: TransactionRecord =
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
        let root = manager.workspace_root.clone();
        let lock = WorkspaceLock::acquire(&root).expect("first lock");
        assert!(matches!(
            WorkspaceLock::acquire(&root),
            Err(TransformError::WorkspaceBusy(_))
        ));
        drop(lock);
        WorkspaceLock::acquire(&root).expect("re-acquire after release");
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
        let lock = WorkspaceLock::acquire(&manager.workspace_root).expect("lock");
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
        assert!(matches!(error, TransformError::WorkspaceBusy(_)));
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
            .apply(
                &prepared,
                "cancelled",
                verification,
                Vec::new(),
                ApplyOptions {
                    force: false,
                    cancellation: Some(token),
                },
            )
            .expect_err("a fired token must short-circuit apply");
        assert!(
            matches!(error, TransformError::Cancelled(0)),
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
