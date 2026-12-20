//! Compare-and-publish for review metadata and requested local reports.
use std::path::{Path, PathBuf};

use codeforge_protocol::path::{RelativePath, WorkspacePath};
use codeforge_workspace::artifact::reject_links;

use super::{CodeForgeEngine, CoreError};

/// Bound output captured before a possibly asynchronous analysis. The workspace
/// lock is held only during final conflict detection and publication.
pub struct ReportTarget<'a> {
    engine: &'a CodeForgeEngine,
    path: WorkspacePath,
    original: Option<Vec<u8>>,
}

impl CodeForgeEngine {
    pub fn report_target(&self, name: &Path) -> Result<ReportTarget<'_>, CoreError> {
        self.require_write()?;
        let invalid = || {
            CoreError::InvalidProject(
                "expected a local report path inside the authorized workspace".to_owned(),
            )
        };
        let relative = if name.is_absolute() {
            // Normalize only the workspace prefix (including Windows verbatim
            // spelling). No link in the output portion is followed.
            let prefix: PathBuf = name
                .components()
                .take(self.root().components().count())
                .collect();
            if prefix.canonicalize()? != self.root() {
                return Err(invalid());
            }
            name.strip_prefix(&prefix).map_err(|_| invalid())?
        } else {
            name
        };
        let relative = RelativePath::parse(relative).map_err(|_| invalid())?;
        let normalized = relative.to_pathbuf();
        let reserved = relative.components().iter().any(|part| {
            let part = part.to_string_lossy();
            part.eq_ignore_ascii_case(".git")
                || part.eq_ignore_ascii_case(".codeforge")
                || cfg!(windows) && part.ends_with(['.', ' '])
        });
        if reserved && normalized != Path::new(".codeforge/baseline.json")
            || !normalized.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("json") || ext.eq_ignore_ascii_case("sarif")
            })
        {
            return Err(invalid());
        }
        let path = WorkspacePath::bind_pending(self.root(), &relative).map_err(|_| invalid())?;
        let original = read_optional(&path)?;
        Ok(ReportTarget {
            engine: self,
            path,
            original,
        })
    }
}

fn read_optional(path: &WorkspacePath) -> Result<Option<Vec<u8>>, CoreError> {
    reject_links(path.root(), path.absolute())?;
    match std::fs::symlink_metadata(path.absolute()) {
        Ok(meta) if meta.is_file() => Ok(Some(std::fs::read(path.absolute())?)),
        Ok(_) => Err(CoreError::InvalidProject(
            "report target must be a regular file".to_owned(),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl ReportTarget<'_> {
    pub fn original(&self) -> Option<&[u8]> {
        self.original.as_deref()
    }

    pub fn publish(self, bytes: &[u8]) -> Result<(), CoreError> {
        self.engine.require_write()?;
        let writer = self.engine.workspace.lock_artifacts()?;
        if self.original != read_optional(&self.path)? {
            return Err(CoreError::InvalidProject(
                "report changed since review".to_owned(),
            ));
        }
        writer.write_if_unchanged(
            &self
                .path
                .relative()
                .expect("report has a relative name")
                .to_pathbuf(),
            self.original.as_deref(),
            bytes,
        )?;
        Ok(())
    }
}
