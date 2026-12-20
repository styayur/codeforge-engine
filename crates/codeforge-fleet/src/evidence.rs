use std::path::{Path, PathBuf};

use crate::cache::sha256;
use codeforge_protocol::{
    BenchmarkResult, Diagnostic, EvidenceBundle, Patch, RiskLevel, ToolchainSnapshot,
    TransformationClass, VerificationEvidence, VerificationResult, diagnostics_to_sarif,
};
use serde::{Deserialize, Serialize};

use crate::FleetError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceSnapshot {
    pub repository: PathBuf,
    pub diagnostics: usize,
    pub verification: VerificationResult,
    pub files: Vec<PathBuf>,
    pub note: String,
}

#[derive(Debug, Clone)]
pub struct EvidenceInput {
    pub id: String,
    pub repository: PathBuf,
    pub commit: Option<String>,
    pub branch: Option<String>,
    pub risk: RiskLevel,
    pub transformation_classes: Vec<TransformationClass>,
    pub baseline: VerificationResult,
    pub after: VerificationResult,
    pub benchmark: Option<BenchmarkResult>,
    pub patch: Option<Patch>,
    pub diagnostics: Vec<Diagnostic>,
    pub before_snapshot: EvidenceSnapshot,
    pub after_snapshot: EvidenceSnapshot,
    pub toolchain: ToolchainSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WrittenEvidence {
    pub bundle: EvidenceBundle,
    pub report_markdown: PathBuf,
    pub report_json: PathBuf,
    pub sarif: PathBuf,
    pub patch_diff: PathBuf,
    pub before_json: PathBuf,
    pub after_json: PathBuf,
    pub tools_json: PathBuf,
}

#[derive(Debug, Clone)]
pub struct EvidenceWriter {
    root: PathBuf,
}

fn report_bytes(value: &impl serde::Serialize) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec_pretty(&codeforge_protocol::redaction::display_value(value)?)
}

impl EvidenceWriter {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn write(&self, input: EvidenceInput) -> Result<WrittenEvidence, FleetError> {
        // The id is text, not a validated component: it is built by joining a run id to
        // a repository name, and that name falls back to the config spelling when the
        // directory name is not UTF-8. `Path::join` with an absolute argument discards
        // the report root outright and `..` walks out of it, so the fragment goes
        // through the shared boundary type before anything is created. A reserved
        // Windows device name is refused for the same reason: `reports\CON` is a write
        // to a console, not to a file.
        let relative = codeforge_protocol::path::RelativePath::parse(Path::new(&input.id))
            .map_err(|error| path_rejected(&input.id, error))?;
        let report_dir =
            codeforge_protocol::path::WorkspacePath::bind_pending(&self.root, &relative)
                .map_err(|error| path_rejected(&input.id, error))?
                .absolute()
                .to_path_buf();
        // The id is immutable. Reserve it before publication and leave any
        // interrupted directory for audit. Only report.json marks completion.
        if relative.components().len() != 1 || has_symlink_ancestor(&report_dir) {
            return Err(FleetError::Io(std::io::Error::other(
                "unsafe report directory",
            )));
        }
        std::fs::create_dir_all(&self.root)?;
        std::fs::create_dir(&report_dir)?;
        let evidence = VerificationEvidence::from_result(&input.after);
        let bundle = EvidenceBundle {
            id: input.id.clone(),
            repository: input.repository.clone(),
            commit: input.commit.clone(),
            branch: input.branch.clone(),
            risk: input.risk,
            transformation_classes: input.transformation_classes.clone(),
            baseline: input.baseline.clone(),
            after: input.after.clone(),
            evidence,
            benchmark: input.benchmark.clone(),
            patch: input.patch.clone(),
            report_dir: report_dir.clone(),
            toolchain: input.toolchain.clone(),
        };

        let report_markdown = report_dir.join("report.md");
        let report_json = report_dir.join("report.json");
        let sarif = report_dir.join("diagnostics.sarif");
        let patch_diff = report_dir.join("patch.diff");
        let before_json = report_dir.join("before.json");
        let after_json = report_dir.join("after.json");
        let tools_json = report_dir.join("tools.json");

        atomic_write(
            &report_markdown,
            codeforge_protocol::redaction::display_text(&render_markdown(
                &bundle,
                &input.diagnostics,
                &input.before_snapshot,
                &input.after_snapshot,
            ))
            .as_bytes(),
        )?;
        atomic_write(
            &sarif,
            report_bytes(&diagnostics_to_sarif(&input.diagnostics))?.as_slice(),
        )?;
        let patch_text = input
            .patch
            .as_ref()
            .map(render_patch)
            .unwrap_or_else(|| "# no patch generated\n".to_owned());
        atomic_write(
            &patch_diff,
            codeforge_protocol::redaction::display_text(&patch_text).as_bytes(),
        )?;
        atomic_write(
            &before_json,
            report_bytes(&input.before_snapshot)?.as_slice(),
        )?;
        atomic_write(&after_json, report_bytes(&input.after_snapshot)?.as_slice())?;
        atomic_write(&tools_json, report_bytes(&input.toolchain)?.as_slice())?;

        let mut hashes = std::collections::BTreeMap::new();
        for path in [
            &report_markdown,
            &sarif,
            &patch_diff,
            &before_json,
            &after_json,
            &tools_json,
        ] {
            let name = path
                .file_name()
                .expect("named report file")
                .to_string_lossy();
            hashes.insert(name, sha256(std::fs::read(path)?));
        }
        atomic_write(
            &report_json,
            report_bytes(&serde_json::json!({
                "bundle": bundle,
                "diagnostics": input.diagnostics,
                "before": input.before_snapshot,
                "after": input.after_snapshot,
                "categories":input.after.categories(),
                "sha256":hashes,
            }))?
            .as_slice(),
        )?;
        tracing::info!(evidence_id = %input.id, "evidence bundle written");
        Ok(WrittenEvidence {
            bundle,
            report_markdown,
            report_json,
            sarif,
            patch_diff,
            before_json,
            after_json,
            tools_json,
        })
    }

    pub fn latest(&self) -> Result<Option<PathBuf>, FleetError> {
        if !self.root.exists() {
            return Ok(None);
        }
        let mut reports = std::fs::read_dir(&self.root)?
            .filter_map(Result::ok)
            // `DirEntry::file_type` reports the entry's own type without
            // following, so a symlinked directory entry is rejected here. The
            // later `report.json` probe and `metadata` call both follow symlinks,
            // which would otherwise let a link inside the evidence root return a
            // path the root does not really contain (PB-07b read-side).
            .filter_map(|entry| match entry.file_type() {
                Ok(file_type) if file_type.is_symlink() => None,
                _ => Some(entry.path()),
            })
            .filter(|path| {
                let marker = path.join("report.json");
                !has_symlink_ancestor(&marker) && marker.is_file()
            })
            .filter_map(|path| {
                std::fs::metadata(&path)
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .map(|modified| (modified, path))
            })
            .collect::<Vec<_>>();
        reports.sort_by_key(|(modified, _)| *modified);
        Ok(reports.pop().map(|(_, path)| path))
    }
}

fn render_markdown(
    bundle: &EvidenceBundle,
    diagnostics: &[Diagnostic],
    before: &EvidenceSnapshot,
    after: &EvidenceSnapshot,
) -> String {
    let classes = if bundle.transformation_classes.is_empty() {
        "none".to_owned()
    } else {
        bundle
            .transformation_classes
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut output = format!(
        "# CodeForge Transformation Report\n\nRepository: `{}`\n\nCommit: {}\n\nBranch: {}\n\nRun: `{}`\n\n## Baseline\n\n{}\n\n## Findings\n\n{} diagnostics\n\n## Changes\n\n",
        bundle.repository.display(),
        bundle.commit.as_deref().unwrap_or("unknown"),
        bundle.branch.as_deref().unwrap_or("unknown"),
        bundle.id,
        render_verification(&bundle.baseline),
        diagnostics.len(),
    );
    if let Some(patch) = &bundle.patch {
        output.push_str(&format!(
            "{} files\n{} additions\n{} deletions\n\n",
            patch.files.len(),
            patch.additions,
            patch.deletions
        ));
    } else {
        output.push_str("No source patch was generated.\n\n");
    }
    output.push_str("## Verification\n\n");
    output.push_str(&render_verification(&bundle.after));
    output.push_str("\n\n## Performance\n\n");
    if let Some(benchmark) = &bundle.benchmark {
        output.push_str(&format!(
            "Benchmark available: yes\n\nBefore median: {:.3} {}\n\nAfter median: {:.3} {}\n\nDelta: {:+.2}%\n\nSamples: {}/{}\n\nWarmup: {}\n\n",
            benchmark.before.median,
            benchmark.before.unit,
            benchmark.after.median,
            benchmark.after.unit,
            benchmark.delta_percent,
            benchmark.before.samples.len(),
            benchmark.after.samples.len(),
            benchmark.warmup
        ));
    } else {
        output.push_str("Benchmark available: no. No performance claim is made.\n\n");
    }
    output.push_str(&format!(
        "## Risk\n\n{}\n\n## Transformation classes\n\n{}\n\n## Evidence\n\n{}\n\n## Rollback\n\nTransaction rollback is recorded in `.codeforge/history` when a source transaction is applied. This report directory is {}. \n\n## Snapshot notes\n\nBefore: {}\n\nAfter: {}\n",
        format!("{:?}", bundle.risk).to_ascii_uppercase(),
        classes,
        bundle.after.categories().into_iter().map(|entry| format!("{:?} ({}) {:?}",entry.category,entry.slot.as_deref().unwrap_or("no producer"),entry.status))
            .collect::<Vec<_>>()
            .join(", "),
        bundle.report_dir.display(),
        before.note,
        after.note,
    ));
    output
}

fn render_verification(result: &VerificationResult) -> String {
    [
        ("Syntax", &result.syntax),
        ("Typecheck", &result.typecheck),
        ("Build", &result.build),
        ("Tests", &result.tests),
        ("Fuzz", &result.fuzz),
        ("Differential", &result.differential),
        ("Benchmark", &result.benchmark),
        ("Equivalence", &result.equivalence),
    ]
    .into_iter()
    .map(|(label, check)| format!("{label}: {:?}", check.status).to_ascii_uppercase())
    .collect::<Vec<_>>()
    .join("\n")
}

fn render_patch(patch: &Patch) -> String {
    let mut output = String::new();
    for file in &patch.files {
        output.push_str(&format!("# {}\n", file.file.display()));
        output.push_str(&file.unified_diff);
        if !file.unified_diff.ends_with('\n') {
            output.push('\n');
        }
    }
    output
}

fn path_rejected(id: &str, error: codeforge_protocol::path::PathBoundary) -> FleetError {
    FleetError::from(crate::FleetFailure::EvidencePathRejected {
        id: id.to_owned(),
        reason: error.to_string(),
    })
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), FleetError> {
    let parent = path.parent().ok_or_else(|| {
        FleetError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("path has no parent: {}", path.display()),
        ))
    })?;
    // The write site must not follow a symlinked ancestor: a link planted in the
    // target directory (or above it) would redirect the evidence write outside
    // the report root. `bind_pending` only proves lexical containment, so the
    // ancestor walk is this writer's own gate, matching the workspace writer's
    // link-ancestor check (ADR-0013 decision 4, path.rs `bind_pending`).
    if has_symlink_ancestor(parent) {
        return Err(FleetError::Io(std::io::Error::other(format!(
            "evidence path has a symlinked ancestor: {}",
            path.display()
        ))));
    }
    std::fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("report"),
        uuid::Uuid::new_v4()
    ));
    {
        // `create_new` rather than `create`: the temp name carries a uuid, so a
        // collision means something already planted this path, which must not be
        // silently truncated.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        std::io::Write::write_all(&mut file, bytes)?;
        file.sync_all()?;
    }
    // TX-03: verify the fsynced bytes match what we intended to write before
    // renaming the temp file into place, so a truncated or corrupted write
    // cannot silently enter the evidence archive.
    let roundtrip = std::fs::read(&temporary)?;
    if roundtrip != bytes {
        let _ = std::fs::remove_file(&temporary);
        return Err(FleetError::Io(std::io::Error::other(format!(
            "evidence write roundtrip mismatch for {}",
            path.display()
        ))));
    }
    std::fs::rename(&temporary, path)?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

/// True if any ancestor directory of `path` (up to the filesystem root) is a
/// symlink. `symlink_metadata` does not follow the link, so this catches a link
/// planted in the target directory or above it before a write redirects outside
/// the report root.
pub(crate) fn has_symlink_ancestor(path: &Path) -> bool {
    let mut current = path;
    loop {
        match std::fs::symlink_metadata(current) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return true;
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if metadata.file_attributes() & 0x400 != 0 {
                        return true;
                    }
                }
            }
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return true,
            _ => {}
        }
        match current.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => current = parent,
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeforge_protocol::{VerificationCheck, VerificationStatus};

    fn input(id: &str, temp: &Path) -> EvidenceInput {
        let baseline = VerificationResult {
            syntax: VerificationCheck::passed("ok", 1),
            ..VerificationResult::default()
        };
        let after = VerificationResult {
            syntax: VerificationCheck::passed("ok", 1),
            tests: VerificationCheck::passed("ok", 1),
            ..VerificationResult::default()
        };
        let snapshot = EvidenceSnapshot {
            repository: temp.to_path_buf(),
            diagnostics: 0,
            verification: baseline.clone(),
            files: Vec::new(),
            note: "snapshot".to_owned(),
        };
        EvidenceInput {
            id: id.to_owned(),
            repository: temp.to_path_buf(),
            commit: Some("abc".to_owned()),
            branch: Some("main".to_owned()),
            risk: RiskLevel::Low,
            transformation_classes: vec![TransformationClass::StyleOnly],
            baseline,
            after,
            benchmark: None,
            patch: None,
            diagnostics: Vec::new(),
            before_snapshot: snapshot.clone(),
            after_snapshot: snapshot,
            toolchain: ToolchainSnapshot::default(),
        }
    }

    #[test]
    fn credential_projection_applies_before_persisting_fleet_reports() {
        let temp = tempfile::tempdir().unwrap();
        let writer = EvidenceWriter::new(temp.path().join("reports"));
        let mut source = input("run-1", temp.path());
        source.before_snapshot.note = "token=synthetic-fleet-value".into();
        let report = writer.write(source).unwrap();
        for path in [
            report.report_json,
            report.report_markdown,
            report.before_json,
        ] {
            let text = std::fs::read_to_string(path).unwrap();
            assert!(text.contains("[REDACTED]"));
            assert!(!text.contains("synthetic-fleet-value"));
        }
    }

    #[test]
    fn writes_complete_evidence_bundle() {
        let temp = tempfile::tempdir().expect("tempdir");
        let writer = EvidenceWriter::new(temp.path().join("reports"));
        let written = writer.write(input("run-1", temp.path())).expect("evidence");
        assert_eq!(written.bundle.evidence.tested, VerificationStatus::Passed);
        assert!(written.report_markdown.is_file());
        assert!(written.sarif.is_file());
        assert!(written.patch_diff.is_file());
        assert!(written.tools_json.is_file());
        let bytes = std::fs::read(&written.report_json).unwrap();
        let report: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let hashes = report["sha256"].as_object().unwrap();
        assert_eq!(hashes.len(), 6);
        for (name, expected) in hashes {
            let content = std::fs::read(written.bundle.report_dir.join(name)).unwrap();
            assert_eq!(*expected, sha256(content));
        }
        assert!(report["categories"].as_array().unwrap().len() >= 8);
        assert!(writer.write(input("run-1", temp.path())).is_err());
        assert_eq!(std::fs::read(&written.report_json).unwrap(), bytes);
    }

    /// PB-07b: an evidence id is text that later becomes a directory fragment. Joined
    /// unchecked, an absolute spelling discards the report root entirely and `..` walks
    /// out of it, so a repository-controlled name chooses where fleet evidence lands.
    #[test]
    fn evidence_ids_cannot_name_a_directory_outside_the_report_root() {
        let temp = tempfile::tempdir().expect("tempdir");
        let writer = EvidenceWriter::new(temp.path().join("reports"));
        let root_of_everything = temp.path().join("elsewhere");
        let root_of_everything = root_of_everything.to_string_lossy().into_owned();

        let escaping: Vec<&str> = vec!["../leaked", "..", "", &root_of_everything];
        #[cfg(windows)]
        let escaping: Vec<&str> = escaping.into_iter().chain(["CON"]).collect();

        for id in escaping {
            let error = writer
                .write(input(id, temp.path()))
                .err()
                .unwrap_or_else(|| panic!("{id:?} must not be accepted as a report directory"));
            match error.failure() {
                Some(crate::FleetFailure::EvidencePathRejected { id: named, .. }) => {
                    assert_eq!(named, id, "the refusal names the id it rejected");
                }
                other => panic!("{id:?} rejected with the wrong variant: {other:?}"),
            }
        }

        assert!(
            !temp.path().join("reports").exists(),
            "a refusal must not create the report root it never wrote to"
        );
        assert!(
            !temp.path().join("leaked").exists(),
            "nothing may be written beside the report root"
        );
    }

    #[test]
    fn latest_uses_modification_time_not_lexical_order() {
        let temp = tempfile::tempdir().expect("tempdir");
        let writer = EvidenceWriter::new(temp.path().join("reports"));
        writer.write(input("z-old", temp.path())).expect("old");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let newer = writer.write(input("a-new", temp.path())).expect("new");
        let latest = writer.latest().expect("latest").expect("some");
        assert_eq!(latest, newest_report_dir(&newer));
    }

    fn newest_report_dir(written: &WrittenEvidence) -> PathBuf {
        written
            .report_markdown
            .parent()
            .expect("report parent")
            .to_path_buf()
    }

    /// PB-07b write-side: `bind_pending` is purely lexical, so it cannot see a
    /// directory link planted at the report directory itself. The writer's own
    /// link-ancestor walk is the only gate. A junction (Windows, no elevation) or
    /// symlink (unix) at the report dir must redirect nothing outside. Mirrors
    /// `workspace::tests::write_artifact_rejects_a_linked_directory_pointing_outside`.
    #[test]
    fn evidence_write_refuses_a_report_directory_that_is_a_link_to_outside() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("reports");
        std::fs::create_dir_all(&root).expect("report root");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&outside).expect("outside");

        let id = "run-linked";
        create_directory_link(&root.join(id), &outside);

        let writer = EvidenceWriter::new(root);
        let error = writer
            .write(input(id, temp.path()))
            .expect_err("a linked report directory must not redirect the write outside");
        assert!(
            matches!(error, FleetError::Io(_)),
            "the link-ancestor walk refuses with an Io error, got {error:?}"
        );
        assert!(
            std::fs::read_dir(&outside)
                .expect("outside")
                .next()
                .is_none(),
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
}
