use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use codeforge_baseline::BaselineStore;
use codeforge_core::{CodeForgeEngine, FixPreview, ReviewOptions};
use codeforge_fleet::{FleetCommand, FleetConfig, FleetRunOptions, FleetRunner};
use codeforge_protocol::redaction::{display_text, display_value};
use codeforge_protocol::{
    CancellationToken, Diagnostic, EngineStatus, FindingDisposition, Patch, RiskLevel,
    WorkspaceSummary,
};
use serde::Serialize;
use tauri::State;
use tokio::sync::{Mutex, RwLock};

fn present(value: impl Serialize) -> Result<serde_json::Value, String> {
    display_value(&value).map_err(|_| "Unable to serialize desktop response".into())
}

#[derive(Default)]
struct DesktopState {
    engine: RwLock<Option<Arc<CodeForgeEngine>>>,
    verification: Mutex<Option<CancellationToken>>,
    previews: Mutex<HashMap<String, codeforge_transform::PreparedChange>>,
}

/// Borrow the same application state in the IPC adapter and in headless
/// handler tests. Tauri still resolves it from the invoking webview.
#[derive(Clone)]
struct CommandState<'a>(&'a DesktopState);

impl std::ops::Deref for CommandState<'_> {
    type Target = DesktopState;

    fn deref(&self) -> &Self::Target {
        self.0
    }
}

impl<'a, R: tauri::Runtime> tauri::ipc::CommandArg<'a, R> for CommandState<'a> {
    fn from_command(
        command: tauri::ipc::CommandItem<'a, R>,
    ) -> Result<Self, tauri::ipc::InvokeError> {
        State::<'a, DesktopState>::from_command(command).map(|managed| Self(managed.inner()))
    }
}

#[derive(Debug, Serialize)]
struct WorkspaceResponse {
    summary: WorkspaceSummary,
    engines: Vec<EngineStatus>,
}

#[derive(Debug, Serialize)]
struct PreviewFile {
    path: PathBuf,
    before: String,
    after: String,
}

#[derive(Debug, Serialize)]
struct FixPreviewResponse {
    preview_id: String,
    diagnostic: Diagnostic,
    patch: Patch,
    files: Vec<PreviewFile>,
}

#[tauri::command]
async fn open_workspace(
    path: PathBuf,
    state: CommandState<'_>,
) -> Result<serde_json::Value, String> {
    let engine = tokio::task::spawn_blocking(move || CodeForgeEngine::open(path))
        .await
        .map_err(|error| display_text(&error.to_string()))?
        .map_err(|error| display_text(&error.to_string()))?;
    let response = WorkspaceResponse {
        summary: engine.summary(),
        engines: engine.engine_statuses(),
    };
    let mut current = state.engine.write().await;
    state.previews.lock().await.clear();
    *current = Some(Arc::new(engine));
    present(response)
}

#[tauri::command]
async fn close_workspace(state: CommandState<'_>) -> Result<(), String> {
    let mut current = state.engine.write().await;
    state.previews.lock().await.clear();
    *current = None;
    Ok(())
}

#[tauri::command]
async fn cancel_verification(state: CommandState<'_>) -> Result<(), String> {
    if let Some(token) = state.verification.lock().await.as_ref() {
        token.cancel();
    }
    Ok(())
}

#[tauri::command]
async fn get_workspace(state: CommandState<'_>) -> Result<serde_json::Value, String> {
    let engine = current_engine(&state).await?;
    present(WorkspaceResponse {
        summary: engine.summary(),
        engines: engine.engine_statuses(),
    })
}

#[tauri::command]
async fn run_review(
    changed_only: bool,
    include_external: bool,
    state: CommandState<'_>,
) -> Result<serde_json::Value, String> {
    let engine = current_engine(&state).await?;
    engine
        .review(ReviewOptions {
            languages: Vec::new(),
            changed_only,
            include_external,
        })
        .await
        .map_err(|error| display_text(&error.to_string()))
        .and_then(present)
}

#[tauri::command]
async fn preview_fix(
    diagnostic_id: String,
    fix_index: usize,
    state: CommandState<'_>,
) -> Result<serde_json::Value, String> {
    let current = state.engine.read().await;
    let engine = current.as_ref().ok_or("Open a repository first")?;
    let FixPreview {
        diagnostic,
        preview,
    } = engine
        .preview_fix(&diagnostic_id, fix_index)
        .map_err(|error| display_text(&error.to_string()))?;
    let preview_id = preview.patch.id.clone();
    let patch = preview.patch.clone();
    let files = preview
        .files
        .iter()
        .map(|file| PreviewFile {
            path: file.relative_path.clone(),
            before: file.before.clone(),
            after: file.after.clone(),
        })
        .collect();
    state
        .previews
        .lock()
        .await
        .insert(preview_id.clone(), preview);
    present(FixPreviewResponse {
        preview_id,
        diagnostic,
        patch,
        files,
    })
}

#[tauri::command]
async fn apply_fix(
    preview_id: String,
    force: bool,
    state: CommandState<'_>,
) -> Result<serde_json::Value, String> {
    let current = state.engine.read().await;
    let engine = current.as_ref().ok_or("Open a repository first")?;
    let preview = state
        .previews
        .lock()
        .await
        .remove(&preview_id)
        .ok_or_else(|| "Preview expired or unavailable".to_owned())?;
    let title = preview
        .patch
        .transformation_ids
        .first()
        .map(|id| format!("Apply fix {id}"))
        .unwrap_or_else(|| "Apply reviewed fix".to_owned());
    engine
        .apply_preview(&preview, title, force)
        .map_err(|error| display_text(&error.to_string()))
        .and_then(present)
}

#[tauri::command]
async fn undo_fix(transaction_id: String, state: CommandState<'_>) -> Result<(), String> {
    let engine = current_engine(&state).await?;
    engine
        .undo(&transaction_id)
        .map_err(|error| display_text(&error.to_string()))
}

#[tauri::command]
async fn list_history(state: CommandState<'_>) -> Result<serde_json::Value, String> {
    let engine = current_engine(&state).await?;
    engine
        .history()
        .map_err(|error| display_text(&error.to_string()))
        .and_then(present)
}

#[tauri::command]
async fn run_verification(
    full: bool,
    state: CommandState<'_>,
) -> Result<serde_json::Value, String> {
    let engine = current_engine(&state).await?;
    let token = CancellationToken::new();
    {
        let mut active = state.verification.lock().await;
        if active.is_some() {
            return Err("Verification is already running".into());
        }
        *active = Some(token.clone());
    }
    let result = engine.verify_with_cancellation(full, token).await;
    *state.verification.lock().await = None;
    result
        .map_err(|error| display_text(&error.to_string()))
        .and_then(present)
}

#[tauri::command]
async fn run_optimization(state: CommandState<'_>) -> Result<serde_json::Value, String> {
    let engine = current_engine(&state).await?;
    engine
        .optimize()
        .await
        .map_err(|error| display_text(&error.to_string()))
        .and_then(present)
}

#[tauri::command]
async fn run_benchmark(
    samples: usize,
    state: CommandState<'_>,
) -> Result<serde_json::Value, String> {
    let engine = current_engine(&state).await?;
    engine
        .benchmark(samples)
        .await
        .map_err(|error| display_text(&error.to_string()))
        .and_then(present)
}

#[tauri::command]
async fn run_fleet(
    command: String,
    config_path: PathBuf,
    risk: Option<String>,
) -> Result<serde_json::Value, String> {
    let operation = match command.to_ascii_lowercase().as_str() {
        "audit" => FleetCommand::Audit,
        "format" | "beautify" => FleetCommand::Format,
        "review" => FleetCommand::Review,
        "refactor" => FleetCommand::Refactor,
        "optimize" => FleetCommand::Optimize,
        "verify" => FleetCommand::Verify,
        "report" => FleetCommand::Report,
        _ => return Err("Unsupported fleet command".into()),
    };
    let config =
        FleetConfig::load(&config_path).map_err(|error| display_text(&error.to_string()))?;
    let mut options = FleetRunOptions::new(operation);
    options.dry_run = true;
    options.apply = false;
    options.open_pr = false;
    if let Some(risk) = risk {
        options.risk = match risk.to_ascii_lowercase().as_str() {
            "low" => RiskLevel::Low,
            "medium" => RiskLevel::Medium,
            "high" => RiskLevel::High,
            "very-high" | "very_high" => RiskLevel::VeryHigh,
            _ => return Err("Invalid risk level".into()),
        };
    }
    FleetRunner::new(config)
        .run(options)
        .await
        .map_err(|error| display_text(&error.to_string()))
        .and_then(present)
}

#[tauri::command]
async fn save_finding_disposition(
    diagnostic: Diagnostic,
    disposition: FindingDisposition,
    reason: Option<String>,
    state: CommandState<'_>,
) -> Result<serde_json::Value, String> {
    let engine = current_engine(&state).await?;
    let target = engine
        .report_target(std::path::Path::new(".codeforge/baseline.json"))
        .map_err(|error| display_text(&error.to_string()))?;
    let mut store = if let Some(bytes) = target.original() {
        let file =
            serde_json::from_slice(bytes).map_err(|error| display_text(&error.to_string()))?;
        BaselineStore::from_file(file).map_err(|error| display_text(&error.to_string()))?
    } else {
        BaselineStore::new()
    };
    let entry = store
        .review(&diagnostic, engine.root(), disposition, reason)
        .map_err(|error| display_text(&error.to_string()))?;
    let bytes = serde_json::to_vec_pretty(store.file())
        .map_err(|error| display_text(&error.to_string()))?;
    target
        .publish(&bytes)
        .map_err(|error| display_text(&error.to_string()))?;
    present(entry)
}

async fn current_engine(state: &CommandState<'_>) -> Result<Arc<CodeForgeEngine>, String> {
    state
        .engine
        .read()
        .await
        .clone()
        .ok_or_else(|| "open a repository before running this command".to_owned())
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(DesktopState::default())
        .invoke_handler(tauri::generate_handler![
            open_workspace,
            close_workspace,
            cancel_verification,
            get_workspace,
            run_review,
            preview_fix,
            apply_fix,
            undo_fix,
            list_history,
            run_verification,
            run_optimization,
            run_benchmark,
            run_fleet,
            save_finding_disposition,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run CodeForge desktop");
}

#[cfg(test)]
mod tests;
