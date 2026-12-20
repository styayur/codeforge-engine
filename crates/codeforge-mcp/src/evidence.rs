use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use codeforge_protocol::{Timestamp, path::RelativePath};
use codeforge_workspace::{WorkspaceManager, artifact::ArtifactWriter, hash_bytes};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::envelope::{ErrorKind, ToolError};
use crate::tools::workspace_error;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Artifact {
    name: String,
    sha256: String,
    bytes: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lease {
    schema_version: u32,
    repository: PathBuf,
    manifest: String,
    manifest_sha256: String,
    artifacts: Vec<Artifact>,
    observed_at: Timestamp,
    expires_at: Timestamp,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Disposal {
    schema_version: u32,
    repository: PathBuf,
    observed_at: Timestamp,
    phase: String,
    intent: Option<String>,
    artifact: Artifact,
    manifests: Vec<String>,
}

struct Record {
    name: String,
    sha256: String,
    artifacts: Vec<Artifact>,
    expires_at: Option<Timestamp>,
    binding: Option<Value>,
}

struct Snapshot {
    records: Vec<Record>,
    journals: Vec<(String, Disposal)>,
    high_water: Option<Timestamp>,
}

fn conflict(message: impl Into<String>) -> ToolError {
    let mut error = transient(message);
    error.retryable = false;
    error
}

fn transient(message: impl Into<String>) -> ToolError {
    ToolError::new(
        "CF_EVIDENCE_LIFECYCLE_INVALID",
        ErrorKind::Conflict,
        message,
    )
}

fn io_error(error: std::io::Error) -> ToolError {
    if matches!(
        error.kind(),
        std::io::ErrorKind::InvalidInput | std::io::ErrorKind::InvalidData
    ) {
        conflict(error.to_string())
    } else {
        transient(error.to_string())
    }
}

pub(crate) fn now() -> Result<Timestamp, ToolError> {
    #[cfg(debug_assertions)]
    if let Ok(path) = std::env::var("CODEFORGE_TEST_EVIDENCE_CLOCK_FILE") {
        let value = std::fs::read_to_string(path).map_err(io_error)?;
        return value
            .trim()
            .parse()
            .map_err(|_| conflict("invalid test clock"));
    }
    Ok(Timestamp::now())
}

pub(crate) fn expiry(arguments: &Value) -> Result<Option<Timestamp>, ToolError> {
    arguments
        .get("expires_at")
        .map(|value| {
            if arguments["destination"]["kind"] != "path" || arguments.get("mode").is_some() {
                return Err(ToolError::invalid_input(
                    "CF_EVIDENCE_RETENTION_OPTIONS",
                    "expires_at requires a path bundle export",
                ));
            }
            let input = value.as_str().ok_or_else(|| {
                ToolError::invalid_input(
                    "CF_EVIDENCE_RETENTION_OPTIONS",
                    "expires_at must be an RFC3339 timestamp",
                )
            })?;
            Timestamp::parse_from_rfc3339(input).map_err(|_| {
                ToolError::invalid_input("CF_EVIDENCE_RETENTION_OPTIONS", "invalid expires_at")
            })
        })
        .transpose()
}

pub(crate) fn directory(workspace: &WorkspaceManager) -> Result<PathBuf, ToolError> {
    let dir = workspace.root().join(".codeforge/evidence");
    for path in [workspace.root().join(".codeforge"), dir.clone()] {
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() && !linked(&meta) => {
                workspace.bind(&path).map_err(workspace_error)?;
            }
            Ok(_) => {
                return Err(conflict(
                    "evidence ancestors must be unlinked workspace directories",
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_error(e)),
        }
    }
    Ok(dir)
}

fn linked(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn flat(name: &str) -> Result<(), ToolError> {
    let relative = RelativePath::parse(Path::new(name)).map_err(|e| conflict(e.to_string()))?;
    if relative.to_pathbuf().components().count() != 1 {
        return Err(conflict("expected a flat evidence filename"));
    }
    Ok(())
}

fn open_entry(dir: &Path, name: &str) -> Result<Option<std::fs::File>, ToolError> {
    flat(name)?;
    let path = dir.join(name);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_error(e)),
    };
    if !meta.is_file() || linked(&meta) {
        return Err(conflict("evidence entry is not an unlinked regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(conflict("evidence entry has multiple hard links"));
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path).map_err(io_error)?;
    let opened = file.metadata().map_err(io_error)?;
    if !opened.is_file() || linked(&opened) {
        return Err(conflict("opened evidence is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.nlink() != 1 {
            return Err(conflict("evidence has multiple hard links"));
        }
        if (meta.dev(), meta.ino()) != (opened.dev(), opened.ino()) {
            return Err(transient("evidence identity changed during read"));
        }
    }
    #[cfg(windows)]
    if windows_links(&file)? != 1 {
        return Err(conflict("evidence has multiple hard links"));
    }
    Ok(Some(file))
}

pub(crate) fn read(dir: &Path, name: &str) -> Result<Option<Vec<u8>>, ToolError> {
    let Some(mut file) = open_entry(dir, name)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut bytes).map_err(io_error)?;
    Ok(Some(bytes))
}

#[cfg(windows)]
fn windows_links(file: &std::fs::File) -> Result<u32, ToolError> {
    use std::os::windows::io::{AsRawHandle, RawHandle};
    #[repr(C)]
    #[derive(Default)]
    struct FileStandardInfo {
        allocation_size: i64,
        end_of_file: i64,
        links: u32,
        delete_pending: u8,
        directory: u8,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            handle: RawHandle,
            class: i32,
            info: *mut FileStandardInfo,
            size: u32,
        ) -> i32;
    }
    let mut info = FileStandardInfo::default();
    // SAFETY: the live handle and buffer match FILE_STANDARD_INFO.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            1,
            &mut info,
            size_of::<FileStandardInfo>() as u32,
        )
    } == 0
    {
        return Err(io_error(std::io::Error::last_os_error()));
    }
    Ok(info.links)
}

fn names(dir: &Path) -> Result<Vec<String>, ToolError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_error(e)),
    };
    let mut names = entries
        .map(|entry| {
            let entry = entry.map_err(io_error)?;
            entry
                .file_name()
                .into_string()
                .map_err(|_| conflict("non-UTF8 evidence name"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    names.sort();
    Ok(names)
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn artifact_index(value: &Value) -> Result<Vec<Artifact>, ToolError> {
    let items = value["artifacts"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            conflict("manifest has no artifact index; cleanup cannot establish all references")
        })?;
    items
        .iter()
        .map(|item| {
            let name = item["name"]
                .as_str()
                .ok_or_else(|| conflict("incomplete artifact name"))?;
            flat(name)?;
            let sha256 = item["sha256"]
                .as_str()
                .filter(|v| digest(v))
                .ok_or_else(|| conflict("invalid artifact digest"))?;
            let bytes = item["bytes"]
                .as_u64()
                .ok_or_else(|| conflict("incomplete artifact size"))?;
            Ok(Artifact {
                name: name.into(),
                sha256: sha256.into(),
                bytes,
            })
        })
        .collect()
}

pub(crate) fn lease(
    workspace: &WorkspaceManager,
    manifest: &Path,
    bytes: &[u8],
    observed_at: Timestamp,
    expires_at: Timestamp,
) -> Result<Lease, ToolError> {
    if expires_at <= observed_at {
        return Err(ToolError::invalid_input(
            "CF_EVIDENCE_RETENTION_OPTIONS",
            "expires_at must be later than the observed export clock",
        ));
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|e| conflict(e.to_string()))?;
    Ok(Lease {
        schema_version: 1,
        repository: workspace.root().to_path_buf(),
        manifest: manifest
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(|| conflict("invalid manifest name"))?
            .into(),
        manifest_sha256: hash_bytes(bytes),
        artifacts: artifact_index(&value)?,
        observed_at,
        expires_at,
    })
}

pub(crate) fn lease_bytes(lease: &Lease) -> Result<(PathBuf, Vec<u8>), ToolError> {
    let relative =
        Path::new(".codeforge/evidence").join(format!("retention-{}.json", lease.manifest_sha256));
    let bytes = serde_json::to_vec_pretty(lease).map_err(|e| conflict(e.to_string()))?;
    Ok((relative, bytes))
}

pub(crate) fn has_lifecycle(dir: &Path) -> Result<bool, ToolError> {
    Ok(names(dir)?
        .iter()
        .any(|name| name.starts_with("retention-") || name.starts_with("disposal-")))
}

pub(crate) fn check_publication(
    dir: &Path,
    relative: &Path,
    bytes: &[u8],
) -> Result<(), ToolError> {
    let name = relative
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or_else(|| conflict("invalid publication name"))?;
    if let Some(existing) = read(dir, name)?
        && existing != bytes
    {
        return Err(ToolError::new(
            "CF_EVIDENCE_PUBLICATION_CONFLICT",
            ErrorKind::Conflict,
            "existing evidence bytes will not be replaced",
        ));
    }
    Ok(())
}

pub(crate) fn prepare_publication(
    workspace: &WorkspaceManager,
    planned: &[(PathBuf, &[u8])],
) -> Result<(), ToolError> {
    let snapshot = checked_snapshot(workspace)?;
    let dir = directory(workspace)?;
    for (relative, bytes) in planned {
        let name = relative.file_name().and_then(|v| v.to_str());
        if snapshot.journals.iter().any(|(id, v)| {
            v.phase == "intent" && Some(v.artifact.name.as_str()) == name && pending(&snapshot, id)
        }) {
            return Err(ToolError::new(
                "CF_EVIDENCE_CLEANUP_PENDING",
                ErrorKind::Conflict,
                "retry cleanup before publishing this artifact again",
            ));
        }
        check_publication(&dir, relative, bytes)?;
    }
    Ok(())
}

pub(crate) fn publication_barrier() -> Result<(), ToolError> {
    #[cfg(debug_assertions)]
    test_barrier("CODEFORGE_TEST_EVIDENCE_PUBLICATION_BARRIER")?;
    Ok(())
}

#[cfg(debug_assertions)]
fn test_barrier(variable: &str) -> Result<(), ToolError> {
    if let Ok(path) = std::env::var(variable) {
        let path = PathBuf::from(path);
        std::fs::write(path.with_extension("ready"), b"locked").map_err(io_error)?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !path.with_extension("release").exists() {
            if std::time::Instant::now() >= deadline {
                return Err(transient("publication test barrier timed out"));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    Ok(())
}

pub(crate) fn publish(
    writer: &ArtifactWriter<'_>,
    dir: &Path,
    relative: &Path,
    bytes: &[u8],
) -> Result<(), ToolError> {
    check_publication(dir, relative, bytes)?;
    writer
        .publish_immutable(relative, bytes)
        .map_err(workspace_error)?;
    Ok(())
}

// Only the next authorized path export can finish a publication, while holding
// the same workspace lock. A staged manifest alone never grants a lease.
pub(crate) fn recover_publication(
    workspace: &WorkspaceManager,
    writer: &ArtifactWriter<'_>,
    previous: Option<&str>,
    previous_manifest: Option<&str>,
    previous_timestamp: Option<u64>,
    capped: bool,
) -> Result<bool, ToolError> {
    let dir = directory(workspace)?;
    let mut ready = None;
    for name in names(&dir)? {
        let Some(id) = name
            .strip_prefix("publish-")
            .and_then(|s| s.strip_suffix(".pending"))
        else {
            continue;
        };
        if !digest(id) {
            return Err(conflict("invalid pending manifest name"));
        }
        let Some(record) = read(&dir, &format!("retention-{id}.json"))? else {
            // Interrupted before the commit point. Preserve unowned files.
            continue;
        };
        if capped {
            return Err(ToolError::new(
                "CF_EVIDENCE_RECOVERY_REQUIRED",
                ErrorKind::Conflict,
                "pending retained publication; inspect and retry an authorized uncapped export before capped publication",
            ));
        }
        let bytes = read(&dir, &name)?.ok_or_else(|| transient("pending manifest disappeared"))?;
        let manifest = format!("manifest-{}.json", &id[..12]);
        let value: Value = serde_json::from_slice(&bytes).map_err(|e| conflict(e.to_string()))?;
        let binding: Lease =
            serde_json::from_slice(&record).map_err(|e| conflict(e.to_string()))?;
        let artifacts = artifact_index(&value)?;
        if hash_bytes(&bytes) != id
            || binding.schema_version != 1
            || binding.manifest_sha256 != id
            || binding.manifest != manifest
            || binding.repository != workspace.root()
            || binding.artifacts != artifacts
            || binding.expires_at <= binding.observed_at
            || value
                .get("retention_binding")
                .is_some_and(|v| *v != retention_binding(&binding))
            || value["schema_version"] != 2
            || value["repository"].as_str() != workspace.root().to_str()
            || value["bundle_hash"]
                != crate::tools::bundle_hash(value["artifacts"].as_array().unwrap())
        {
            return Err(conflict(
                "pending publication does not match its retention record",
            ));
        }
        if let Some(existing) = read(&dir, &manifest)? {
            if existing != bytes {
                return Err(conflict("conflicting published manifest"));
            }
            discard_stage(&dir, &name, &bytes)?;
            continue;
        }
        let mut seen = std::collections::BTreeSet::new();
        if ready.is_some()
            || value["prev_hash"] != json!(previous)
            || value
                .get("prev_manifest_sha256")
                .is_some_and(|v| *v != json!(previous_manifest))
            || value["generated_at"]
                .as_u64()
                .is_none_or(|t| previous_timestamp.is_some_and(|p| t <= p))
        {
            return Err(conflict("pending publication has an ambiguous predecessor"));
        }
        for item in &artifacts {
            if !owned(item)
                || !seen.insert(&item.name)
                || read(&dir, &item.name)?
                    .is_none_or(|v| v.len() as u64 != item.bytes || hash_bytes(&v) != item.sha256)
            {
                return Err(conflict("pending artifact missing, altered or unsupported"));
            }
        }
        ready = Some((name, manifest, bytes));
    }
    if let Some((name, manifest, bytes)) = ready {
        publish(
            writer,
            &dir,
            &Path::new(".codeforge/evidence").join(manifest),
            &bytes,
        )?;
        discard_stage(&dir, &name, &bytes)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

pub(crate) fn discard_stage(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), ToolError> {
    if name != format!("publish-{}.pending", hash_bytes(bytes))
        || read(dir, name)?.as_deref() != Some(bytes)
    {
        return Err(conflict("pending manifest changed during publication"));
    }
    std::fs::remove_file(dir.join(name)).map_err(io_error)
}

pub(crate) fn after_lease() -> Result<(), ToolError> {
    #[cfg(debug_assertions)]
    test_barrier("CODEFORGE_TEST_LEASE_BARRIER")?;
    Ok(())
}

fn retention_binding(lease: &Lease) -> Value {
    json!({"observed_at":lease.observed_at, "expires_at":lease.expires_at})
}

// The lifecycle parser also supports older standalone records with no
// predecessor metadata. A public operation must first verify the whole chain.
fn checked_snapshot(workspace: &WorkspaceManager) -> Result<Snapshot, ToolError> {
    let dir = directory(workspace)?;
    crate::tools::manifest_head(&dir, true).map_err(|_| {
        conflict("cannot establish an intact manifest chain; artifacts remain pinned")
    })?;
    let mut state = snapshot(workspace)?;
    // Validate historical disposal journals against their original clocks
    // first. An unbound sidecar cannot confer new authority to delete.
    for record in &mut state.records {
        if record.binding.is_none() {
            record.expires_at = None;
        }
    }
    Ok(state)
}

fn snapshot(workspace: &WorkspaceManager) -> Result<Snapshot, ToolError> {
    let dir = directory(workspace)?;
    let mut leases = BTreeMap::new();
    let mut journals = Vec::new();
    let mut records = Vec::new();
    let mut high_water = None;
    for name in names(&dir)? {
        if !name.ends_with(".json") {
            continue;
        }
        if name.starts_with("retention-") {
            let bytes =
                read(&dir, &name)?.ok_or_else(|| transient("retention disappeared during read"))?;
            let lease: Lease =
                serde_json::from_slice(&bytes).map_err(|e| conflict(e.to_string()))?;
            if lease.schema_version != 1
                || lease.repository != workspace.root()
                || !digest(&lease.manifest_sha256)
                || name != format!("retention-{}.json", lease.manifest_sha256)
                || lease.expires_at <= lease.observed_at
                || lease.artifacts.is_empty()
            {
                return Err(conflict("invalid or foreign retention record"));
            }
            flat(&lease.manifest)?;
            high_water = high_water.max(Some(lease.observed_at));
            if leases.insert(lease.manifest.clone(), lease).is_some() {
                return Err(conflict(
                    "multiple retention records bind the same manifest",
                ));
            }
        } else if name.starts_with("disposal-") {
            let bytes =
                read(&dir, &name)?.ok_or_else(|| transient("disposal disappeared during read"))?;
            if name != format!("disposal-{}.json", hash_bytes(&bytes)) {
                return Err(conflict("disposal filename digest mismatch"));
            }
            let journal: Disposal =
                serde_json::from_slice(&bytes).map_err(|e| conflict(e.to_string()))?;
            if journal.schema_version != 1
                || journal.repository != workspace.root()
                || !matches!(journal.phase.as_str(), "intent" | "removed")
                || !digest(&journal.artifact.sha256)
                || journal.manifests.is_empty()
                || journal.manifests.iter().any(|v| !digest(v))
            {
                return Err(conflict("invalid or foreign disposal record"));
            }
            flat(&journal.artifact.name)?;
            high_water = high_water.max(Some(journal.observed_at));
            journals.push((hash_bytes(&bytes), journal));
        } else if name.starts_with("manifest-") {
            let bytes =
                read(&dir, &name)?.ok_or_else(|| transient("manifest disappeared during read"))?;
            let value: Value =
                serde_json::from_slice(&bytes).map_err(|e| conflict(e.to_string()))?;
            let artifacts = artifact_index(&value)?;
            if value["schema_version"] != 2
                || value["repository"].as_str() != workspace.root().to_str()
                || name != format!("manifest-{}.json", &hash_bytes(&bytes)[..12])
            {
                return Err(conflict(
                    "unsupported or foreign manifest; objects remain pinned",
                ));
            }
            records.push(Record {
                name,
                sha256: hash_bytes(&bytes),
                artifacts,
                expires_at: None,
                binding: value.get("retention_binding").cloned(),
            });
        }
    }
    for record in &mut records {
        if let Some(lease) = leases.remove(&record.name) {
            if lease.manifest_sha256 != record.sha256
                || lease.artifacts != record.artifacts
                || record
                    .binding
                    .as_ref()
                    .is_some_and(|v| *v != retention_binding(&lease))
            {
                return Err(conflict("retained manifest was altered"));
            }
            record.expires_at = Some(lease.expires_at);
        } else if record.binding.as_ref().is_some_and(|v| !v.is_null()) {
            return Err(conflict("manifest requires a missing retention record"));
        }
    }
    if !leases.is_empty() {
        return Err(conflict(
            "retention references a missing manifest; artifacts remain pinned",
        ));
    }
    let mut artifacts = BTreeMap::new();
    for record in &records {
        let mut seen = std::collections::BTreeSet::new();
        for artifact in &record.artifacts {
            if !seen.insert(&artifact.name) {
                return Err(conflict("duplicate manifest artifact name"));
            }
            if let Some(previous) = artifacts.insert(&artifact.name, artifact)
                && previous != artifact
            {
                return Err(conflict(
                    "conflicting artifact identities share a store name",
                ));
            }
        }
    }
    for (id, journal) in &journals {
        if !owned(&journal.artifact) {
            return Err(conflict("disposal does not name a supported artifact"));
        }
        if journal.phase == "removed" {
            let intent = journals
                .iter()
                .find(|(hash, v)| Some(hash) == journal.intent.as_ref() && v.phase == "intent")
                .ok_or_else(|| conflict("disposal completion has no intent"))?;
            if journal.artifact != intent.1.artifact
                || journal.manifests != intent.1.manifests
                || journal.observed_at < intent.1.observed_at
            {
                return Err(conflict("disposal completion differs from intent"));
            }
        } else if journal.intent.is_some() {
            return Err(conflict(format!("intent {id} has an unexpected parent")));
        }
        for manifest in &journal.manifests {
            if !records.iter().any(|r| {
                &r.sha256 == manifest
                    && r.artifacts.contains(&journal.artifact)
                    && r.expires_at
                        .is_some_and(|expiry| expiry <= journal.observed_at)
            }) {
                return Err(conflict("disposal references missing or changed manifest"));
            }
        }
    }
    Ok(Snapshot {
        records,
        journals,
        high_water,
    })
}

fn removed(snapshot: &Snapshot, manifest: &str, artifact: &Artifact) -> bool {
    snapshot.journals.iter().any(|(_, v)| {
        v.phase == "removed"
            && v.artifact == *artifact
            && v.manifests.iter().any(|id| id == manifest)
    })
}

fn pending(snapshot: &Snapshot, id: &str) -> bool {
    !snapshot
        .journals
        .iter()
        .any(|(_, v)| v.phase == "removed" && v.intent.as_deref() == Some(id))
}

fn status(
    snapshot: &Snapshot,
    dir: &Path,
    record: &Record,
    artifact: &Artifact,
    now: Timestamp,
) -> Value {
    let reference = match record.expires_at {
        Some(expiry) if now >= expiry => "expired",
        Some(_) => "valid",
        None => "retained",
    };
    let state = if removed(snapshot, &record.sha256, artifact) {
        "cleaned"
    } else {
        match read(dir, &artifact.name) {
            Ok(Some(bytes))
                if hash_bytes(&bytes) == artifact.sha256
                    && bytes.len() as u64 == artifact.bytes =>
            {
                "present"
            }
            Ok(Some(_)) => "corrupted",
            Ok(None)
                if snapshot.journals.iter().any(|(id, v)| {
                    v.phase == "intent"
                        && v.artifact == *artifact
                        && v.manifests.contains(&record.sha256)
                        && pending(snapshot, id)
                }) =>
            {
                "cleanup_pending"
            }
            Ok(None) => "missing",
            Err(_) => "unreadable",
        }
    };
    json!({"manifest": record.name, "manifest_sha256": record.sha256, "artifact": artifact.name, "sha256": artifact.sha256, "expires_at": record.expires_at, "reference_status": reference, "artifact_status": state})
}

pub(crate) fn inspect(workspace: &WorkspaceManager) -> Result<Value, ToolError> {
    let snapshot = checked_snapshot(workspace)?;
    let dir = directory(workspace)?;
    let now = now()?;
    let references = snapshot
        .records
        .iter()
        .flat_map(|r| {
            r.artifacts
                .iter()
                .map(|a| status(&snapshot, &dir, r, a, now))
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"observed_at": now, "clock_moved_backwards": snapshot.high_water.is_some_and(|v| now < v), "references": references, "occupied_bytes": occupancy(&dir)?}),
    )
}

fn owned(artifact: &Artifact) -> bool {
    ["evidence.json", "diagnostics.sarif", "report.md"]
        .into_iter()
        .any(|logical| {
            let (stem, ext) = logical.rsplit_once('.').unwrap();
            artifact.name == format!("{stem}-{}.{ext}", &artifact.sha256[..12])
        })
}

fn live(snapshot: &Snapshot, name: &str, now: Timestamp) -> bool {
    snapshot.records.iter().any(|record| {
        record.expires_at.is_none_or(|expiry| now < expiry)
            && record.artifacts.iter().any(|artifact| {
                // A legacy disposal is historical evidence only. If its object
                // reappears under a shared name, it remains pinned.
                artifact.name == name
                    && (record.binding.is_none() || !removed(snapshot, &record.sha256, artifact))
            })
    })
}

fn journal(writer: &ArtifactWriter<'_>, dir: &Path, value: &Disposal) -> Result<String, ToolError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| conflict(e.to_string()))?;
    let id = hash_bytes(&bytes);
    let relative = Path::new(".codeforge/evidence").join(format!("disposal-{id}.json"));
    publish(writer, dir, &relative, &bytes)?;
    Ok(id)
}

pub(crate) fn occupancy(dir: &Path) -> Result<u64, ToolError> {
    names(dir)?.into_iter().try_fold(0u64, |sum, name| {
        let file = open_entry(dir, &name)?
            .ok_or_else(|| transient("evidence disappeared during occupancy measurement"))?;
        sum.checked_add(file.metadata().map_err(io_error)?.len())
            .ok_or_else(|| conflict("evidence occupancy overflow"))
    })
}

pub(crate) fn cleanup(
    workspace: &WorkspaceManager,
    writer: &ArtifactWriter<'_>,
) -> Result<Value, ToolError> {
    let mut snapshot = checked_snapshot(workspace)?;
    let dir = directory(workspace)?;
    let now = now()?;
    if snapshot.high_water.is_some_and(|v| now < v) {
        return Err(ToolError::new(
            "CF_EVIDENCE_CLOCK_BACKWARDS",
            ErrorKind::Conflict,
            "cleanup refused after clock rollback",
        ));
    }
    let before = occupancy(&dir)?;
    let mut intents = snapshot
        .journals
        .iter()
        .filter(|(id, v)| v.phase == "intent" && pending(&snapshot, id))
        .cloned()
        .collect::<Vec<_>>();
    let mut skipped = Vec::new();
    let mut candidates = BTreeMap::<String, Artifact>::new();
    for record in &snapshot.records {
        if record.expires_at.is_some_and(|expiry| now >= expiry) {
            for artifact in &record.artifacts {
                if !owned(artifact) {
                    skipped.push(json!({"artifact": artifact.name, "reason": "unsupported"}));
                }
                if owned(artifact)
                    && !removed(&snapshot, &record.sha256, artifact)
                    && !live(&snapshot, &artifact.name, now)
                {
                    candidates.insert(artifact.name.clone(), artifact.clone());
                }
            }
        }
    }
    for artifact in candidates.into_values() {
        if intents
            .iter()
            .any(|(_, v)| v.artifact.name == artifact.name)
        {
            continue;
        }
        let bytes = match read(&dir, &artifact.name)? {
            Some(bytes) => bytes,
            None => {
                skipped.push(json!({"artifact": artifact.name, "reason": "missing"}));
                continue;
            }
        };
        if hash_bytes(&bytes) != artifact.sha256 || bytes.len() as u64 != artifact.bytes {
            skipped.push(json!({"artifact": artifact.name, "reason": "corrupted"}));
            continue;
        }
        let manifests = snapshot
            .records
            .iter()
            .filter(|r| {
                r.artifacts.contains(&artifact) && !removed(&snapshot, &r.sha256, &artifact)
            })
            .map(|r| r.sha256.clone())
            .collect::<Vec<_>>();
        let intent = Disposal {
            schema_version: 1,
            repository: workspace.root().into(),
            observed_at: now,
            phase: "intent".into(),
            intent: None,
            artifact,
            manifests,
        };
        let id = journal(writer, &dir, &intent)?;
        snapshot.journals.push((id.clone(), intent.clone()));
        intents.push((id, intent));
    }
    let mut deleted = Vec::new();
    let mut completed = Vec::new();
    let mut released = 0u64;
    for (id, intent) in intents {
        if live(&snapshot, &intent.artifact.name, now) {
            skipped
                .push(json!({"artifact": intent.artifact.name, "reason": "pinned_pending_intent"}));
            continue;
        }
        if !owned(&intent.artifact) {
            return Err(conflict(
                "cleanup intent does not name a supported store artifact",
            ));
        }
        if let Some(bytes) = read(&dir, &intent.artifact.name)
            .map_err(|e| cleanup_failure(&dir, &deleted, released, &e.message))?
        {
            if hash_bytes(&bytes) != intent.artifact.sha256
                || bytes.len() as u64 != intent.artifact.bytes
            {
                return Err(cleanup_failure(
                    &dir,
                    &deleted,
                    released,
                    "cleanup target changed",
                ));
            }
            #[cfg(debug_assertions)]
            if std::env::var("CODEFORGE_TEST_FAIL_CLEANUP_COUNT")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .is_some_and(|n| deleted.len() >= n)
            {
                return Err(cleanup_failure(
                    &dir,
                    &deleted,
                    released,
                    "injected deletion failure",
                ));
            }
            std::fs::remove_file(dir.join(&intent.artifact.name))
                .map_err(|e| cleanup_failure(&dir, &deleted, released, &e.to_string()))?;
            released += bytes.len() as u64;
            deleted.push(intent.artifact.name.clone());
            #[cfg(debug_assertions)]
            test_barrier("CODEFORGE_TEST_DISPOSAL_BARRIER")?;
            #[cfg(debug_assertions)]
            if std::env::var_os("CODEFORGE_TEST_FAIL_DISPOSAL_COMPLETION").is_some() {
                return Err(cleanup_failure(
                    &dir,
                    &deleted,
                    released,
                    "injected completion failure",
                ));
            }
        }
        let mut result = intent.clone();
        result.phase = "removed".into();
        result.intent = Some(id);
        result.observed_at = now;
        let hash = journal(writer, &dir, &result)
            .map_err(|e| cleanup_failure(&dir, &deleted, released, &e.message))?;
        completed.push(hash.clone());
        snapshot.journals.push((hash, result));
    }
    Ok(
        json!({"deleted": deleted, "completed": completed, "skipped": skipped, "complete": skipped.is_empty(), "released_bytes": released, "occupied_before": before, "occupied_bytes": occupancy(&dir)?, "observed_at": now}),
    )
}

fn cleanup_failure(dir: &Path, deleted: &[String], released: u64, reason: &str) -> ToolError {
    ToolError::new("CF_EVIDENCE_CLEANUP_FAILED", ErrorKind::Conflict, "cleanup incomplete; persisted intents can be retried")
        .with_details(json!({"reason": reason, "deleted": deleted, "released_bytes": released, "occupied_bytes": occupancy(dir).ok()}))
}

pub(crate) fn cleaned(
    dir: &Path,
    manifest_sha256: &str,
    name: &str,
    sha256: &str,
) -> Result<bool, ToolError> {
    if !has_lifecycle(dir)? {
        return Ok(false);
    }
    let root = dir
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| conflict("invalid evidence directory"))?;
    let workspace = WorkspaceManager::open(root).map_err(workspace_error)?;
    let snapshot = checked_snapshot(&workspace)?;
    Ok(snapshot.journals.iter().any(|(_, journal)| {
        journal.phase == "removed"
            && journal.artifact.name == name
            && journal.artifact.sha256 == sha256
            && journal.manifests.iter().any(|v| v == manifest_sha256)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_invalid(error: ToolError, retryable: bool) {
        assert_eq!(error.code, "CF_EVIDENCE_LIFECYCLE_INVALID");
        assert_eq!(error.kind, ErrorKind::Conflict);
        assert_eq!(error.retryable, retryable);
        let envelope = crate::envelope::failure("synthetic", "evidence_retention", error);
        assert_eq!(envelope["error"]["retryable"], retryable);
    }

    #[test]
    fn lifecycle_invalid_records_require_repair_not_unchanged_retry() {
        let root = tempfile::tempdir().unwrap();
        let workspace = WorkspaceManager::open(root.path()).unwrap();
        let dir = directory(&workspace).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let artifact = Artifact {
            name: format!("evidence-{}.json", &hash_bytes(b"{}")[..12]),
            sha256: hash_bytes(b"{}"),
            bytes: 2,
        };
        for bytes in [
            b"not json".to_vec(),
            serde_json::to_vec(&json!({"schema_version":2,"repository":"foreign-root","artifacts":[artifact]})).unwrap(),
            serde_json::to_vec(&json!({"schema_version":2,"repository":workspace.root(),"artifacts":[{"name":"../outside","sha256":"invalid","bytes":2}]})).unwrap(),
        ] {
            let name = format!("manifest-{}.json", &hash_bytes(&bytes)[..12]);
            std::fs::write(dir.join(&name), bytes).unwrap();
            assert_invalid(snapshot(&workspace).err().unwrap(), false);
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        let bytes = serde_json::to_vec(
            &json!({"schema_version":2,"repository":workspace.root(),"artifacts":[artifact]}),
        )
        .unwrap();
        let manifest = format!("manifest-{}.json", &hash_bytes(&bytes)[..12]);
        let lease = lease(
            &workspace,
            Path::new(&manifest),
            &bytes,
            "2026-12-19T00:00:00Z".parse().unwrap(),
            "2026-12-20T00:00:00Z".parse().unwrap(),
        )
        .unwrap();
        let (relative, rules) = lease_bytes(&lease).unwrap();
        std::fs::write(workspace.root().join(relative), rules).unwrap();
        assert_invalid(snapshot(&workspace).err().unwrap(), false);
        std::fs::write(dir.join(&manifest), &bytes).unwrap();
        assert!(snapshot(&workspace).is_ok());
        // An individually parseable legacy lease is insufficient for disposal.
        assert_invalid(checked_snapshot(&workspace).err().unwrap(), false);
        std::fs::write(dir.join(manifest), b"changed digest").unwrap();
        assert_invalid(snapshot(&workspace).err().unwrap(), false);
    }

    #[test]
    fn lifecycle_transient_io_remains_retryable_without_global_conflict_change() {
        for kind in [
            std::io::ErrorKind::WouldBlock,
            std::io::ErrorKind::Interrupted,
            std::io::ErrorKind::TimedOut,
        ] {
            assert_invalid(io_error(std::io::Error::from(kind)), true);
        }
        for kind in [
            std::io::ErrorKind::InvalidInput,
            std::io::ErrorKind::InvalidData,
        ] {
            assert_invalid(io_error(std::io::Error::from(kind)), false);
        }
        assert_invalid(transient("record disappeared during read"), true);
        assert!(ToolError::new("CF_WORKSPACE_BUSY", ErrorKind::Conflict, "busy").retryable);
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("linked.json"), b"{}").unwrap();
        std::fs::hard_link(
            root.path().join("linked.json"),
            root.path().join("alias.json"),
        )
        .unwrap();
        assert_invalid(read(root.path(), "linked.json").err().unwrap(), false);
    }
}
