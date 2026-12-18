use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::Subcommand;
use codeforge_protocol::adapter_v1::Manifest;

const MAX_MANIFEST_BYTES: u64 = 16 * 1024;
const MAX_ROOT_ENTRIES: usize = 256;

#[derive(Debug, Subcommand)]
pub(crate) enum AdapterCommand {
    /// List declared adapter metadata (JSON); never starts a tool.
    Discover {
        /// Directory containing adapter.json or immediate adapter subdirectories.
        #[arg(long)]
        root: PathBuf,
    },
    /// Show one adapter's declared metadata (JSON); never starts a tool.
    Describe {
        #[arg(long)]
        root: PathBuf,
        id: String,
    },
    /// Start one trusted Windows executable for a handshake only (not sandboxed).
    ///
    /// Run only an executable and installation directory you trust. The child starts
    /// in that directory with no inherited environment or workspace arguments.
    /// Timeout cleanup targets the direct child only.
    #[cfg(windows)]
    Probe {
        #[arg(long)]
        root: PathBuf,
        id: String,
        /// Explicit host launch grant: absolute local .exe path. Never taken from a manifest.
        #[arg(long)]
        grant_executable: PathBuf,
    },
}

pub(crate) async fn run(command: AdapterCommand) -> Result<()> {
    match command {
        AdapterCommand::Discover { root } => {
            super::print_json(&discover(&root)?.into_values().collect::<Vec<_>>())
        }
        AdapterCommand::Describe { root, id } => super::print_json(&describe(&root, &id)?),
        #[cfg(windows)]
        AdapterCommand::Probe {
            root,
            id,
            grant_executable,
        } => super::print_json(&windows::probe(&grant_executable, &describe(&root, &id)?).await?),
    }
}

fn describe(root: &Path, id: &str) -> Result<Manifest> {
    discover(root)?
        .remove(id)
        .ok_or_else(|| anyhow!("adapter not found"))
}

fn discover(root: &Path) -> Result<BTreeMap<String, Manifest>> {
    let mut manifests = BTreeMap::new();
    read_manifest(&root.join("adapter.json"), &mut manifests)?;
    for (index, entry) in fs::read_dir(root)
        .context("cannot read adapter discovery root")?
        .enumerate()
    {
        if index >= MAX_ROOT_ENTRIES {
            bail!("adapter discovery root exceeds entry limit");
        }
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            read_manifest(&entry.path().join("adapter.json"), &mut manifests)?;
        }
    }
    Ok(manifests)
}

fn read_manifest(path: &Path, manifests: &mut BTreeMap<String, Manifest>) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("cannot inspect adapter manifest"),
    };
    if !metadata.is_file() {
        bail!("adapter manifest must be a regular file: {path:?}");
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        bail!("adapter manifest exceeds byte limit: {path:?}");
    }
    let manifest: Manifest = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow!("invalid adapter manifest JSON: {path:?}"))?;
    manifest
        .validate()
        .map_err(|message| anyhow!("{message}: {path:?}"))?;
    if manifests.contains_key(&manifest.id) {
        bail!("duplicate adapter ID: {:?}", manifest.id);
    }
    manifests.insert(manifest.id.clone(), manifest);
    Ok(())
}

// Probe is exposed only on Windows, where the granted .exe is started directly by
// CreateProcess, with no implicit shell fallback for unrecognized executables.
#[cfg(windows)]
mod windows {
    use super::*;
    use std::io::{self, PipeReader, PipeWriter, Write};
    use std::os::windows::io::{AsRawHandle, RawHandle};
    use std::path::{Component, Prefix};
    use std::process::Stdio;
    use std::time::Duration;

    use codeforge_protocol::adapter_v1::{MAX_FRAME_BYTES, Request, Response};
    use tokio::process::{Child, Command};
    use tokio::sync::oneshot;
    use tokio::time::{Instant, timeout, timeout_at};

    const DEADLINE: Duration = Duration::from_secs(2);
    const CLEANUP_DEADLINE: Duration = Duration::from_secs(1);

    pub(super) async fn probe(grant: &Path, manifest: &Manifest) -> Result<Response> {
        if !is_local_absolute_exe(grant) {
            bail!("adapter launch grant must name an absolute local .exe");
        }
        let program = grant
            .canonicalize()
            .context("cannot resolve launch grant")?;
        if !is_local_absolute_exe(&program) || !program.is_file() {
            bail!("adapter launch grant must resolve to a regular local .exe");
        }
        let request = Request::hello(&manifest.id).map_err(|message| anyhow!(message))?;
        let mut input = serde_json::to_vec(&request)?;
        input.push(b'\n');
        if input.len() > MAX_FRAME_BYTES {
            bail!("adapter request exceeds byte limit");
        }

        // Only the explicit host path reaches Command. No manifest arguments,
        // environment or workspace path are passed. This is not a sandbox.
        prevent_cli_stdio_inheritance().context("cannot protect CLI stdio handles")?;
        let (child_stdin, stdin) = io::pipe()?;
        let (stdout, child_stdout) = io::pipe()?;
        let deadline = Instant::now() + DEADLINE;
        let mut child = Command::new(&program)
            .current_dir(program.parent().context("launch grant has no parent")?)
            .env_clear()
            .stdin(child_stdin)
            .stdout(child_stdout)
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("cannot start granted adapter")?;
        let result = match timeout_at(
            deadline,
            exchange(&mut child, &request, stdin, stdout, input),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(anyhow!("adapter handshake timed out")),
        };
        if let Err(error) = result {
            // Never wait indefinitely for a pipe or a descendant. Reap the direct
            // child, or report cleanup failure; kill_on_drop is a final fallback.
            if let Err(cleanup) = cleanup(&mut child).await {
                return Err(error.context(format!("adapter cleanup failed: {cleanup:#}")));
            }
            return Err(error);
        }
        result
    }

    fn prevent_cli_stdio_inheritance() -> io::Result<()> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetHandleInformation(handle: RawHandle, mask: u32, flags: u32) -> i32;
        }
        const HANDLE_FLAG_INHERIT: u32 = 1;
        // Windows may pass inheritable handles beyond the child's configured
        // stdio. A caller's capture pipe must not outlive this one-shot CLI in a
        // descendant. We do not close handles or alter any non-inheritance flag.
        for handle in [
            io::stdin().as_raw_handle(),
            io::stdout().as_raw_handle(),
            io::stderr().as_raw_handle(),
        ] {
            if handle.is_null() || handle.addr() == usize::MAX {
                continue;
            }
            // SAFETY: the process owns these standard handles; the API
            // changes only the specified flag and takes no ownership.
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    fn is_local_absolute_exe(path: &Path) -> bool {
        path.is_absolute()
            && matches!(path.components().next(), Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            && path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    }

    async fn exchange(
        child: &mut Child,
        request: &Request,
        mut stdin: PipeWriter,
        stdout: PipeReader,
        input: Vec<u8>,
    ) -> Result<Response> {
        // Windows pipe I/O can block if descendants inherit the adapter's handles.
        // A single detached worker, not a Tokio blocking task, lets this one-shot
        // CLI exit after the deadline without joining that worker at shutdown.
        let (tx, rx) = oneshot::channel();
        std::thread::Builder::new()
            .name("adapter-stdio".into())
            .spawn(move || {
                let result = (|| -> Result<Vec<u8>> {
                    stdin.write_all(&input).context("adapter stdin failed")?;
                    drop(stdin);
                    let mut bytes = Vec::new();
                    stdout
                        .take((MAX_FRAME_BYTES + 1) as u64)
                        .read_to_end(&mut bytes)
                        .context("adapter stdout failed")?;
                    Ok(bytes)
                })();
                let _ = tx.send(result);
            })
            .context("cannot start adapter stdio worker")?;
        let bytes = rx.await.context("adapter stdio worker stopped")??;
        if bytes.len() > MAX_FRAME_BYTES {
            bail!("adapter response exceeds byte limit");
        }
        let frame = bytes
            .strip_suffix(b"\n")
            .filter(|line| !line.contains(&b'\n'))
            .context("adapter must emit exactly one LF-terminated JSON line")?;
        let response = serde_json::from_slice(frame)
            .map_err(|_| anyhow!("invalid adapter handshake response"))?;
        request
            .validate_ack(&response)
            .map_err(|message| anyhow!(message))?;
        if !child.wait().await?.success() {
            bail!("adapter exited unsuccessfully");
        }
        Ok(response)
    }

    async fn cleanup(child: &mut Child) -> Result<()> {
        if child.try_wait()?.is_none() {
            child.start_kill()?;
            timeout(CLEANUP_DEADLINE, child.wait())
                .await
                .context("timed out waiting for direct adapter child")??;
        }
        Ok(())
    }
}
