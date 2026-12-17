//! Server-side memory of what this process actually did, keyed by request id.
//!
//! `evidence_export` cannot ask the caller what happened: a `correlation` object
//! supplied in `arguments` is an assertion, not evidence. This ledger is the
//! server's own record of the previews, transactions and verification runs it
//! produced, so an export can name which links of the chain are resolved and
//! which are missing, and can reject a self-reported id that does not match.
//!
//! The ledger lives in the `McpServer` instance, so it covers one stdio session in
//! one process. A chain split across sessions is reported as missing rather than
//! silently joined by root path.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use codeforge_protocol::DetailedVerificationResult;

/// Same order of magnitude as the preview cache. A stdio session does not hold
/// thousands of requests, but an unbounded map would let a long-lived server grow
/// without limit while correlating nothing.
const MAX_RECORDS: usize = 64;
const RECORD_TTL: Duration = Duration::from_secs(1800);

/// The chain stages an export reports on, in the order a change would travel.
const STAGES: [&str; 4] = ["workspace", "preview", "transaction", "verification"];

#[derive(Default)]
struct LedgerState {
    records: HashMap<String, TaskRecord>,
    /// Counted separately because the two produce different `missing` reasons:
    /// capacity loss and expiry loss are not the same claim about the chain.
    capacity_evictions: usize,
    ttl_evictions: usize,
}

struct TaskRecord {
    touched: Instant,
    root: Option<PathBuf>,
    mixed_workspaces: bool,
    previews: Vec<String>,
    transactions: Vec<TransactionRecord>,
    plans: Vec<PlanRecord>,
    verification: Option<VerificationRecord>,
}

struct TransactionRecord {
    id: String,
    root: PathBuf,
    preview_id: Option<String>,
    file_count: usize,
    at: u64,
}

struct PlanRecord {
    plan_hash: String,
    root: PathBuf,
    check_count: usize,
    at: u64,
}

struct VerificationRecord {
    plan_hash: String,
    root: PathBuf,
    result: DetailedVerificationResult,
    at: u64,
}

/// Bounded, TTL'd record of per-request work, safe to share across the dispatch
/// tasks of one server.
#[derive(Default)]
pub struct TaskLedger {
    state: Mutex<LedgerState>,
}

impl TaskLedger {
    fn lock(&self) -> std::sync::MutexGuard<'_, LedgerState> {
        // A poisoned ledger must not disable correlation for every later request:
        // the records are plain data, so recovering the inner state is safe here in
        // a way it would not be for a lock guarding a half-written structure.
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Opens the record for `request_id`, applying TTL and capacity eviction, runs
    /// `f` on it and returns its result.
    ///
    /// Eviction happens on write, not on a timer: the ledger is only read at export
    /// time, so a background task would spend the session's life finding nothing.
    fn with_record(&self, request_id: &str, root: &Path, f: impl FnOnce(&mut TaskRecord)) {
        let mut state = self.lock();
        let now = Instant::now();
        let before = state.records.len();
        state
            .records
            .retain(|_, record| now.duration_since(record.touched) < RECORD_TTL);
        state.ttl_evictions += before.saturating_sub(state.records.len());
        if state.records.len() >= MAX_RECORDS {
            // Drop the least recently touched record other than the one being
            // written, so the incoming request is never the one discarded.
            if let Some(oldest) = state
                .records
                .iter()
                .filter(|(key, _)| **key != request_id)
                .min_by_key(|(_, record)| record.touched)
                .map(|(key, _)| key.clone())
            {
                state.records.remove(&oldest);
                state.capacity_evictions += 1;
            }
        }
        let record = state
            .records
            .entry(request_id.to_owned())
            .or_insert_with(|| TaskRecord {
                touched: now,
                root: Some(root.to_path_buf()),
                mixed_workspaces: false,
                previews: Vec::new(),
                transactions: Vec::new(),
                plans: Vec::new(),
                verification: None,
            });
        record.touched = now;
        record.mixed_workspaces |= record.root.as_deref() != Some(root);
        f(record)
    }

    /// Records that a preview was produced for this request and workspace.
    pub fn record_preview(&self, request_id: &str, root: &Path, preview_id: &str) {
        self.with_record(request_id, root, |record| {
            if !record.previews.iter().any(|id| id == preview_id) {
                record.previews.push(preview_id.to_owned());
            }
        });
    }

    /// Records that a transaction was applied, naming the preview it came from when
    /// the caller supplied one.
    pub fn record_apply(
        &self,
        request_id: &str,
        root: &Path,
        preview_id: Option<&str>,
        transaction_id: &str,
        file_count: usize,
    ) {
        self.with_record(request_id, root, |record| {
            record.transactions.push(TransactionRecord {
                id: transaction_id.to_owned(),
                root: root.to_path_buf(),
                preview_id: preview_id.filter(|id| !id.is_empty()).map(str::to_owned),
                file_count,
                at: unix_seconds(),
            });
        });
    }

    /// Records a verification plan, so an export can show the plan the caller was
    /// handed rather than one rebuilt at export time.
    pub fn record_plan(&self, request_id: &str, root: &Path, plan_hash: &str, check_count: usize) {
        self.with_record(request_id, root, |record| {
            record.plans.push(PlanRecord {
                plan_hash: plan_hash.to_owned(),
                root: root.to_path_buf(),
                check_count,
                at: unix_seconds(),
            });
        });
    }

    /// Records a verification run with the result itself, so the export reports the
    /// categories that run actually produced instead of re-deriving a level.
    pub fn record_verification(
        &self,
        request_id: &str,
        root: &Path,
        plan_hash: &str,
        result: DetailedVerificationResult,
    ) {
        self.with_record(request_id, root, |record| {
            record.verification = Some(VerificationRecord {
                plan_hash: plan_hash.to_owned(),
                root: root.to_path_buf(),
                result,
                at: unix_seconds(),
            });
        });
    }

    pub(crate) fn export_snapshot(
        &self,
        request_id: Option<&str>,
        root: &Path,
    ) -> Option<(Value, Option<DetailedVerificationResult>)> {
        let state = self.lock();
        let record = request_id.and_then(|id| state.records.get(id));
        if record
            .is_some_and(|record| record.mixed_workspaces || record.root.as_deref() != Some(root))
        {
            return None;
        }
        Some((
            Self::correlation_from_state(&state, request_id),
            record
                .and_then(|record| record.verification.as_ref())
                .map(|entry| entry.result.clone()),
        ))
    }

    /// Whether this request produced the preview carrying `preview_id`.
    pub fn has_preview(&self, request_id: &str, preview_id: &str) -> bool {
        self.lock()
            .records
            .get(request_id)
            .is_some_and(|record| record.previews.iter().any(|id| id == preview_id))
    }

    /// Whether this request produced a transaction carrying `transaction_id`.
    pub fn has_transaction(&self, request_id: &str, transaction_id: &str) -> bool {
        self.lock().records.get(request_id).is_some_and(|record| {
            record
                .transactions
                .iter()
                .any(|entry| entry.id == transaction_id)
        })
    }

    /// Whether this request produced a verification whose plan hash matches.
    pub fn has_verification_plan(&self, request_id: &str, plan_hash: &str) -> bool {
        self.lock().records.get(request_id).is_some_and(|record| {
            record
                .verification
                .as_ref()
                .is_some_and(|entry| entry.plan_hash == plan_hash)
        })
    }

    /// The verification result this request produced, when there was one.
    ///
    /// An export reports the categories of the run that actually happened rather
    /// than re-deriving a level from a fresh probe.
    pub fn recorded_verification(&self, request_id: &str) -> Option<DetailedVerificationResult> {
        self.lock()
            .records
            .get(request_id)
            .and_then(|record| record.verification.as_ref())
            .map(|entry| entry.result.clone())
    }

    /// Builds the `correlation` object for an export.
    ///
    /// Every stage is always reported. A stage with no record lands in `missing`
    /// with an observable reason; nothing is omitted and nothing is filled with a
    /// placeholder. Reasons state what the ledger can see, not a reconstruction of
    /// why a record disappeared.
    pub fn correlation(&self, request_id: Option<&str>) -> Value {
        Self::correlation_from_state(&self.lock(), request_id)
    }

    fn correlation_from_state(state: &LedgerState, request_id: Option<&str>) -> Value {
        let Some(id) = request_id else {
            return correlation_value(
                json!(null),
                Vec::new(),
                STAGES
                    .iter()
                    .map(|stage| gap(stage, "no_request_id"))
                    .collect(),
                json!(null),
                json!([]),
                json!([]),
                json!([]),
                None,
            );
        };
        let Some(record) = state.records.get(id) else {
            // The request id was supplied but nothing was ever recorded against it,
            // which is a different claim from "no request id reached the server".
            let mut missing = STAGES
                .iter()
                .map(|stage| gap(stage, "no_record"))
                .collect::<Vec<_>>();
            // The record is gone and records have been dropped before, so expiry or
            // capacity loss is a live candidate. Both are reported as candidates;
            // neither is claimed as the confirmed cause of this particular gap.
            if state.ttl_evictions > 0 {
                missing.push(gap("ledger", "expired"));
            }
            if state.capacity_evictions > 0 {
                missing.push(gap("ledger", "ledger_overflow"));
            }
            return correlation_value(
                json!(id),
                Vec::new(),
                missing,
                json!(null),
                json!([]),
                json!([]),
                json!([]),
                None,
            );
        };

        let mut resolved = Vec::new();
        let mut missing = Vec::new();
        if record.root.is_some() {
            resolved.push("workspace");
        } else {
            missing.push(gap("workspace", "no_workspace"));
        }
        if record.previews.is_empty() {
            missing.push(gap("preview", "no_preview"));
        } else {
            resolved.push("preview");
        }
        if record.transactions.is_empty() {
            missing.push(gap("transaction", "no_transaction"));
        } else {
            resolved.push("transaction");
        }
        if record.verification.is_none() {
            missing.push(gap("verification", "no_verification"));
        } else {
            resolved.push("verification");
        }

        correlation_value(
            json!(id),
            resolved,
            missing,
            record
                .root
                .as_ref()
                .map(|path| json!(path))
                .unwrap_or(json!(null)),
            json!(record.previews),
            json!(
                record
                    .transactions
                    .iter()
                    .map(|entry| json!({
                        "transaction_id": entry.id,
                        "preview_id": entry.preview_id,
                        "files": entry.file_count,
                        "root": entry.root,
                        "at": entry.at,
                    }))
                    .collect::<Vec<_>>()
            ),
            json!(
                record
                    .plans
                    .iter()
                    .map(|entry| json!({
                        "plan_hash": entry.plan_hash,
                        "checks": entry.check_count,
                        "root": entry.root,
                        "at": entry.at,
                    }))
                    .collect::<Vec<_>>()
            ),
            record.verification.as_ref().map(|entry| {
                json!({
                    "plan_hash": entry.plan_hash,
                    "categories": entry.result.categories(),
                    "root": entry.root,
                    "at": entry.at,
                })
            }),
        )
    }
}

fn gap(stage: &str, reason: &str) -> Value {
    json!({ "stage": stage, "reason": reason })
}

#[allow(clippy::too_many_arguments)]
fn correlation_value(
    request_id: Value,
    resolved: Vec<&str>,
    missing: Vec<Value>,
    workspace: Value,
    previews: Value,
    transactions: Value,
    plans: Value,
    verification: Option<Value>,
) -> Value {
    json!({
        "request_id": request_id,
        "resolved": resolved,
        "missing": missing,
        "workspace": workspace,
        "previews": previews,
        "transactions": transactions,
        "plans": plans,
        "verification": verification,
        "scope": "single_session",
    })
}

fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reasons_of(correlation: &Value) -> Vec<String> {
        correlation["missing"]
            .as_array()
            .expect("missing must be an array")
            .iter()
            .map(|entry| entry["reason"].as_str().expect("reason").to_owned())
            .collect()
    }

    #[test]
    fn records_are_keyed_by_request_and_never_joined_by_root() {
        let ledger = TaskLedger::default();
        let root = Path::new("/workspace");
        ledger.record_preview("req-a", root, "preview-a");
        ledger.record_apply("req-b", root, Some("preview-b"), "transaction-b", 1);

        let a = ledger.correlation(Some("req-a"));
        let reasons = reasons_of(&a);
        assert!(
            reasons.contains(&"no_transaction".to_owned()),
            "a shared workspace is not a correlation: {reasons:?}"
        );
        assert_eq!(
            a["transactions"].as_array().expect("transactions").len(),
            0,
            "req-b's transaction must not appear in req-a's chain"
        );
        assert_eq!(
            ledger.correlation(Some("req-b"))["transactions"]
                .as_array()
                .expect("transactions")
                .len(),
            1
        );
    }

    #[test]
    fn export_snapshot_keeps_workspace_and_verification_consistent_after_new_records() {
        let ledger = TaskLedger::default();
        let root = Path::new("/first");
        let other = Path::new("/second");
        ledger.record_preview("request", root, "preview-first");
        let mut first_result = DetailedVerificationResult::default();
        first_result.build.status = codeforge_protocol::VerificationStatus::Passed;
        ledger.record_verification("request", root, "plan-first", first_result.clone());
        let (correlation, verification) = ledger
            .export_snapshot(Some("request"), root)
            .expect("snapshot");
        assert!(ledger.export_snapshot(Some("request"), other).is_none());
        ledger.record_preview("request", other, "preview-second");
        ledger.record_verification(
            "request",
            other,
            "plan-second",
            DetailedVerificationResult::default(),
        );
        assert_eq!(correlation["workspace"], json!(root));
        assert_eq!(correlation["previews"], json!(["preview-first"]));
        assert_eq!(correlation["verification"]["plan_hash"], "plan-first");
        assert_eq!(verification, Some(first_result));
        assert!(ledger.export_snapshot(Some("request"), root).is_none());
        assert!(ledger.export_snapshot(Some("request"), other).is_none());
        assert!(ledger.export_snapshot(Some("unknown"), other).is_some());
        assert!(ledger.export_snapshot(None, other).is_some());
    }

    #[test]
    fn an_unrecorded_request_reports_no_record_for_every_stage() {
        let ledger = TaskLedger::default();
        let correlation = ledger.correlation(Some("req-unknown"));
        assert_eq!(correlation["request_id"], "req-unknown");
        assert!(
            correlation["resolved"]
                .as_array()
                .expect("resolved")
                .is_empty()
        );
        let stages: Vec<&str> = correlation["missing"]
            .as_array()
            .expect("missing")
            .iter()
            .map(|entry| entry["stage"].as_str().expect("stage"))
            .collect();
        for stage in STAGES {
            assert!(
                stages.contains(&stage),
                "{stage} must be reported, got {stages:?}"
            );
        }
        assert!(
            reasons_of(&correlation)
                .iter()
                .all(|reason| reason == "no_record")
        );
    }

    #[test]
    fn a_missing_request_id_is_distinguished_from_an_empty_record() {
        let ledger = TaskLedger::default();
        let correlation = ledger.correlation(None);
        assert!(correlation["request_id"].is_null());
        assert!(
            reasons_of(&correlation)
                .iter()
                .all(|reason| reason == "no_request_id")
        );
    }

    #[test]
    fn capacity_eviction_is_reported_as_a_candidate_not_a_confirmed_cause() {
        let ledger = TaskLedger::default();
        for index in 0..(MAX_RECORDS + 5) {
            ledger.record_preview(
                &format!("req-{index}"),
                Path::new("/workspace"),
                &format!("preview-{index}"),
            );
        }
        let dropped = ledger.correlation(Some("req-0"));
        let reasons = reasons_of(&dropped);
        assert!(
            reasons.iter().any(|reason| reason == "ledger_overflow"),
            "a dropped record must say the ledger overflowed: {reasons:?}"
        );
        assert!(
            !reasons.iter().any(|reason| reason == "expired"),
            "nothing expired here, so expiry must not be claimed"
        );
        let kept = ledger.correlation(Some(&format!("req-{}", MAX_RECORDS + 4)));
        assert!(
            kept["resolved"]
                .as_array()
                .expect("resolved")
                .contains(&json!("preview")),
            "the record still held must keep its resolved stage"
        );
    }

    #[test]
    fn ttl_eviction_on_write_reports_expiry_without_waiting() {
        let ledger = TaskLedger::default();
        let root = Path::new("/workspace");
        ledger.record_preview("expired", root, "preview-old");
        ledger.record_preview("live", root, "preview-live");
        ledger
            .lock()
            .records
            .get_mut("expired")
            .expect("record")
            .touched = Instant::now() - RECORD_TTL - Duration::from_secs(1);

        assert!(ledger.has_preview("expired", "preview-old"));
        assert_eq!(ledger.lock().ttl_evictions, 0);
        ledger.record_preview("new", root, "preview-new");

        assert!(!ledger.has_preview("expired", "preview-old"));
        assert!(ledger.has_preview("live", "preview-live"));
        assert!(ledger.has_preview("new", "preview-new"));
        assert_eq!(ledger.lock().ttl_evictions, 1);
        let correlation = ledger.correlation(Some("expired"));
        assert!(
            correlation["resolved"]
                .as_array()
                .expect("resolved")
                .is_empty()
        );
        for stage in STAGES {
            assert!(
                correlation["missing"]
                    .as_array()
                    .expect("missing")
                    .iter()
                    .any(|entry| entry["stage"] == stage && entry["reason"] == "no_record")
            );
        }
        let reasons = reasons_of(&correlation);
        assert!(reasons.iter().any(|reason| reason == "expired"));
        assert!(!reasons.iter().any(|reason| reason == "ledger_overflow"));
    }

    #[test]
    fn a_recorded_verification_supplies_the_categories_the_export_reports() {
        let ledger = TaskLedger::default();
        let root = Path::new("/workspace");
        assert!(ledger.recorded_verification("req-a").is_none());
        let mut result = DetailedVerificationResult::default();
        result.syntax.status = codeforge_protocol::VerificationStatus::Passed;
        ledger.record_verification("req-a", root, "plan-hash", result.clone());
        let recorded = ledger
            .recorded_verification("req-a")
            .expect("the run must be recoverable");
        assert_eq!(recorded, result);
        assert!(ledger.has_verification_plan("req-a", "plan-hash"));
        assert!(!ledger.has_verification_plan("req-b", "plan-hash"));
        let correlation = ledger.correlation(Some("req-a"));
        assert!(
            correlation["resolved"]
                .as_array()
                .expect("resolved")
                .contains(&json!("verification"))
        );
        assert!(
            correlation["verification"]["categories"]
                .as_array()
                .expect("categories")
                .iter()
                .any(|entry| entry["category"] == "static_analysis" && entry["status"] == "passed")
        );
    }
}
