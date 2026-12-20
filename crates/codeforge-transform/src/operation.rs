//! A read model of the existing transaction journal. Its extension is the
//! state machine. Never accept a caller's account of a commit.
use super::*;
use codeforge_workspace::{artifact::reject_links, hash_bytes};
use serde::Serialize;
use serde_json::json;

#[derive(Debug, Clone, Serialize)]
pub struct OperationTransaction {
    pub sequence: u64,
    pub prev_hash: String,
    pub transaction_id: String,
    pub request_id: Uuid,
    pub evidence_id: Uuid,
    pub preview_id: String,
    pub status: &'static str,
    pub created_at: Timestamp,
    pub integrity: String,
    pub files: usize,
    pub changes: Vec<serde_json::Value>,
    pub receipt_pending: bool,
}

impl TransactionManager {
    pub fn with_operation(mut self, id: Uuid, request: Uuid) -> Self {
        self.operation = Some((id, request));
        self
    }

    pub fn workspace_hash(&self) -> String {
        hash_bytes(self.workspace_root.as_os_str().as_encoded_bytes())
    }

    fn revocation(&self, tx: &StoredTransactionRecord) -> Result<Vec<u8>, TransformError> {
        let mut entry = json!({"schema_version":1,"status":"revoked",
            "evidence_id":format!("revoked-{}",tx.id),"transaction_id":tx.id,
            "operation_id":tx.evidence.as_ref().map(|e| e.operation_id),
            "prev_hash":tx.integrity});
        entry["content_hash"] = json!(hash_bytes(&serde_json::to_vec(&entry)?));
        Ok(serde_json::to_vec(&entry)?)
    }

    // Never rewrite the original. A crash between rename and this receipt is
    // observable and recover(id) can finish it without reapplying the undo.
    pub(super) fn record_revocation(
        &self,
        tx: &StoredTransactionRecord,
    ) -> Result<(), TransformError> {
        let path = self.history_path(&tx.id).with_extension("revocation");
        reject_links(&self.workspace_root, &path)?;
        let bytes = self.revocation(tx)?;
        if !path.try_exists()? {
            let mut temp = tempfile::NamedTempFile::new_in(self.history_dir())?;
            temp.write_all(&bytes)?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(&path).map_err(|e| {
                std::io::Error::other(format!(
                    "transaction {} revoked, receipt pending; recover by id: {}",
                    tx.id, e.error
                ))
            })?;
            sync_parent(&path)?;
        }
        if fs::read(path)? != bytes {
            return Err(TransformError::CorruptTransaction(tx.id.clone()));
        }
        Ok(())
    }

    /// Reads only verified, explicitly bound records for this workspace.
    /// Old records are readable through history(), never inferred as matches.
    pub fn operation_history(
        &self,
        operation: Uuid,
    ) -> Result<Vec<OperationTransaction>, TransformError> {
        let dir = self.history_dir();
        reject_links(&self.workspace_root, &dir)?;
        let mut entries = Vec::<OperationTransaction>::new();
        if !dir.try_exists()? {
            return Ok(entries);
        }
        for item in fs::read_dir(dir)? {
            let path = item?.path();
            let status = match path.extension().and_then(|s| s.to_str()) {
                Some("pending") => "pending",
                Some("json") => "committed",
                Some("undoing") => "undoing",
                Some("revoked") => "revoked",
                Some("aborted") => "aborted",
                _ => continue,
            };
            reject_links(&self.workspace_root, &path)?;
            let id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if !valid_transaction_id(id) {
                continue;
            }
            let corrupt = || TransformError::CorruptTransaction(id.to_owned());
            let tx: StoredTransactionRecord =
                serde_json::from_slice(&fs::read(&path)?).map_err(|_| corrupt())?;
            let Some(ref e) = tx.evidence else { continue };
            self.verify_integrity(&tx)?;
            if e.operation_id != operation {
                continue;
            }
            if tx.id != id
                || e.workspace_hash != self.workspace_hash()
                || entries.iter().any(|prior| {
                    prior.transaction_id == id
                        || prior.preview_id == e.preview_id
                        || prior.evidence_id == e.evidence_id
                })
            {
                return Err(corrupt());
            }
            let receipt = path.with_extension("revocation");
            reject_links(&self.workspace_root, &receipt)?;
            let recorded = receipt.try_exists()?;
            if recorded && (status != "revoked" || fs::read(&receipt)? != self.revocation(&tx)?) {
                return Err(corrupt());
            }
            entries.push(OperationTransaction {
                sequence:e.sequence, prev_hash:e.prev_hash.clone(),
                transaction_id:tx.id, request_id:e.request_id,evidence_id:e.evidence_id,
                preview_id:e.preview_id.clone(), status,created_at:tx.created_at,
                integrity:tx.integrity.ok_or_else(corrupt)?, files:tx.files.len(),
                changes:tx.files.iter().map(|f|json!({"path":f.path, "before_hash":f.before_hash,"after_hash":f.after_hash})).collect(),
                receipt_pending:status=="revoked" && !recorded,
            });
        }
        entries.sort_by_key(|t| t.sequence);
        let mut previous = "";
        for (i, entry) in entries.iter().enumerate() {
            if entry.sequence != i as u64 || entry.prev_hash != previous {
                return Err(TransformError::CorruptTransaction(
                    entry.transaction_id.clone(),
                ));
            }
            previous = &entry.integrity;
        }
        Ok(entries)
    }
}
