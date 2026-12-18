use std::collections::BTreeMap;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand};
use codeforge_protocol::adapter_v1::Manifest;
use codeforge_protocol::path::path_might_be_within;

const MAX_MANIFEST_BYTES: u64 = 16 * 1024;
const MAX_ROOT_ENTRIES: usize = 256;
const REGISTERED_PREFIX: &str = "registered-";

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub(crate) struct AdapterLocation {
    /// Directory containing adapter.json or immediate adapter subdirectories.
    #[arg(long)]
    root: Option<PathBuf>,
    /// Explicit user-managed catalog of registered manifests.
    #[arg(long)]
    catalog: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum AdapterCommand {
    /// Register one v1 manifest as metadata only; never starts a tool.
    Register {
        /// Existing trusted, user-managed catalog outside the analyzed workspace.
        #[arg(long)]
        catalog: PathBuf,
        /// Analyzed workspace to exclude from registration writes.
        #[arg(long)]
        workspace: PathBuf,
        /// Path to one local v1 JSON manifest.
        #[arg(long)]
        manifest: PathBuf,
    },
    /// List declared adapter metadata (JSON); never starts a tool.
    Discover {
        #[command(flatten)]
        location: AdapterLocation,
    },
    /// Show one adapter's declared metadata (JSON); never starts a tool.
    Describe {
        #[command(flatten)]
        location: AdapterLocation,
        id: String,
    },
    /// Start one trusted Windows executable for a handshake only (not sandboxed).
    ///
    /// Run only an executable and installation directory you trust. The child starts
    /// in that directory with no inherited environment or workspace arguments.
    /// Timeout cleanup targets the direct child only.
    #[cfg(windows)]
    Probe {
        #[command(flatten)]
        location: AdapterLocation,
        id: String,
        /// Explicit host launch grant: absolute local .exe path. Never taken from a manifest.
        #[arg(long)]
        grant_executable: PathBuf,
    },
    /// Diagnose one UTF-8 file using a trusted Windows executable (not sandboxed).
    ///
    /// Grants are explicit and local. Only the selected file's text is sent,
    /// after negotiation. Ctrl+C stops the session and reaps the direct child;
    /// descendant cleanup and OS confinement are not provided.
    #[cfg(windows)]
    Diagnose {
        #[command(flatten)]
        location: AdapterLocation,
        id: String,
        #[arg(long)]
        grant_executable: PathBuf,
        /// Absolute local workspace containing the file.
        #[arg(long)]
        workspace: PathBuf,
        /// Explicit source grant: must resolve to exactly --workspace.
        #[arg(long)]
        grant_source_workspace: PathBuf,
        /// One relative file within the granted workspace.
        #[arg(long)]
        file: PathBuf,
    },
}

pub(crate) async fn run(command: AdapterCommand) -> Result<()> {
    match command {
        AdapterCommand::Register {
            catalog,
            workspace,
            manifest,
        } => super::print_json(&register(&catalog, &workspace, &manifest)?),
        AdapterCommand::Discover { location } => {
            super::print_json(&location.discover()?.into_values().collect::<Vec<_>>())
        }
        AdapterCommand::Describe { location, id } => super::print_json(&location.describe(&id)?),
        #[cfg(windows)]
        AdapterCommand::Probe {
            location,
            id,
            grant_executable,
        } => super::print_json(&windows::probe(&grant_executable, &location.describe(&id)?).await?),
        #[cfg(windows)]
        AdapterCommand::Diagnose {
            mut location,
            id,
            grant_executable,
            workspace,
            grant_source_workspace,
            file,
        } => {
            if let Some(catalog) = &location.catalog {
                location.catalog = Some(catalog_outside_workspace(catalog, &workspace)?);
            }
            super::print_json(
                &windows::diagnose(
                    &grant_executable,
                    &workspace,
                    &grant_source_workspace,
                    &file,
                    &location.describe(&id)?,
                )
                .await?,
            )
        }
    }
}

impl AdapterLocation {
    fn discover(&self) -> Result<BTreeMap<String, Manifest>> {
        if let Some(catalog) = &self.catalog {
            discover_catalog(catalog)
        } else {
            discover_root(
                self.root
                    .as_deref()
                    .context("adapter location is required")?,
            )
        }
    }

    fn describe(&self, id: &str) -> Result<Manifest> {
        self.discover()?
            .remove(id)
            .ok_or_else(|| anyhow!("adapter not found"))
    }
}

fn discover_root(root: &Path) -> Result<BTreeMap<String, Manifest>> {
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
    let (manifest, _) = decode_manifest(File::open(path)?, path)?;
    if manifests.contains_key(&manifest.id) {
        bail!("duplicate adapter ID: {:?}", manifest.id);
    }
    manifests.insert(manifest.id.clone(), manifest);
    Ok(())
}

fn decode_manifest(file: File, path: &Path) -> Result<(Manifest, Vec<u8>)> {
    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        bail!("adapter manifest exceeds byte limit: {path:?}");
    }
    let manifest: Manifest = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow!("invalid adapter manifest JSON: {path:?}"))?;
    manifest
        .validate()
        .map_err(|message| anyhow!("{message}: {path:?}"))?;
    Ok((manifest, bytes))
}

fn registered_filename(id: &str) -> String {
    // The codec permits only ASCII alphanumerics, '-' and '_'. The prefix
    // avoids Windows device names; case variants contend for the same entry.
    format!("{REGISTERED_PREFIX}{}.json", id.to_ascii_lowercase())
}

fn register(catalog: &Path, workspace: &Path, input: &Path) -> Result<Manifest> {
    let catalog = catalog_outside_workspace(catalog, workspace)?;
    let input = checked_path(input, false).context("cannot use registration manifest")?;
    let (manifest, bytes) = decode_manifest(open_catalog_manifest(&input)?, &input)?;
    let filename = registered_filename(&manifest.id);
    for entry in fs::read_dir(&catalog)? {
        if entry?.file_name().eq_ignore_ascii_case(&filename) {
            bail!(
                "adapter registration already exists for ID {:?}",
                manifest.id
            );
        }
    }
    let destination = catalog.join(filename);
    let staging_path = catalog.join(format!(".adapter-{}.tmp", uuid::Uuid::new_v4()));
    let mut staged = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging_path)
        .context("cannot stage adapter registration")?;
    let written = staged.write_all(&bytes).and_then(|()| staged.sync_all());
    drop(staged);
    let published = written
        .context("cannot write adapter registration")
        .and_then(|()| {
            // No fallback to a rename which can overwrite an entry, or to
            // writing a visible partial manifest.
            match fs::hard_link(&staging_path, destination) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    bail!(
                        "adapter registration already exists for ID {:?}",
                        manifest.id
                    )
                }
                Err(error) => Err(error).context("cannot publish adapter registration"),
            }
        });
    let cleanup = fs::remove_file(&staging_path);
    published?;
    cleanup.context("adapter registration published, but staging cleanup failed")?;
    Ok(manifest)
}

fn discover_catalog(catalog: &Path) -> Result<BTreeMap<String, Manifest>> {
    let catalog = checked_path(catalog, true).context("cannot use adapter catalog")?;
    let mut manifests = BTreeMap::new();
    for entry in fs::read_dir(catalog)? {
        let entry = entry?;
        let name = entry.file_name();
        let folded = name.to_ascii_lowercase();
        let folded = folded.as_encoded_bytes();
        if !folded.starts_with(REGISTERED_PREFIX.as_bytes()) || !folded.ends_with(b".json") {
            continue;
        }
        let path = entry.path();
        let (manifest, _) = decode_manifest(open_catalog_manifest(&path)?, &path)?;
        if name != registered_filename(&manifest.id).as_str() {
            bail!("registered adapter filename does not match its ID: {path:?}");
        }
        manifests.insert(manifest.id.clone(), manifest);
    }
    Ok(manifests)
}

fn catalog_outside_workspace(catalog: &Path, workspace: &Path) -> Result<PathBuf> {
    let workspace = workspace
        .canonicalize()
        .context("cannot resolve analyzed workspace")?;
    if !workspace.is_dir() {
        bail!("analyzed workspace must be an existing directory");
    }
    let catalog = checked_path(catalog, true).context("cannot use adapter catalog")?;
    if path_might_be_within(&workspace, &catalog) {
        bail!("adapter catalog must be outside the analyzed workspace");
    }
    Ok(catalog)
}

fn checked_path(path: &Path, directory: bool) -> Result<PathBuf> {
    if path.as_os_str().is_empty() {
        bail!("an explicit adapter path is required");
    }
    let path = std::env::current_dir()?.join(path);
    #[cfg(windows)]
    if !path.is_absolute()
        || path.components().any(|part| {
            matches!(part, std::path::Component::Normal(name) if name.as_encoded_bytes().contains(&b':'))
        })
    {
        bail!("adapter paths must not use drive-relative paths or alternate streams");
    }
    // Trust the caller-managed directory, not links in its supplied spelling.
    for ancestor in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        // A Windows disk/UNC prefix alone is not a directory (its rooted
        // spelling is checked on the next iteration).
        if ancestor.as_os_str().is_empty() || !ancestor.has_root() {
            continue;
        }
        let meta = fs::symlink_metadata(ancestor)
            .with_context(|| format!("cannot inspect adapter path: {ancestor:?}"))?;
        if is_link(&meta)
            || !(if ancestor == path && !directory {
                meta.is_file()
            } else {
                meta.is_dir()
            })
        {
            bail!(
                "adapter path must use existing unlinked directories and regular manifest files: {ancestor:?}"
            );
        }
    }
    path.canonicalize().context("cannot resolve adapter path")
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn open_catalog_manifest(path: &Path) -> Result<File> {
    let before = fs::symlink_metadata(path)?;
    if is_link(&before) || !before.is_file() {
        bail!("adapter manifest must be an unlinked regular file: {path:?}");
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if is_link(&opened) || !opened.is_file() {
        bail!("adapter manifest must be an unlinked regular file: {path:?}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (before.dev(), before.ino()) != (opened.dev(), opened.ino()) || opened.nlink() != 1 {
            bail!("adapter manifest must be an unlinked regular file: {path:?}");
        }
    }
    #[cfg(windows)]
    if windows_link_count(&file)? != 1 {
        bail!("adapter manifest must be an unlinked regular file: {path:?}");
    }
    Ok(file)
}

#[cfg(windows)]
fn windows_link_count(file: &File) -> Result<u32> {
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
    const FILE_STANDARD_INFO: i32 = 1;
    let mut info = FileStandardInfo::default();
    // SAFETY: the handle is live and the buffer matches FILE_STANDARD_INFO.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_STANDARD_INFO,
            &mut info,
            size_of::<FileStandardInfo>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error())
            .context("cannot inspect adapter manifest links");
    }
    Ok(info.links)
}

// Execution is exposed only on Windows, where the granted .exe is started directly by
// CreateProcess, with no implicit shell fallback for unrecognized executables.
#[cfg(windows)]
mod windows {
    use super::*;
    use std::future::Future;
    use std::io::{self, BufRead, BufReader, PipeReader, PipeWriter, Write};
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, RawHandle};
    use std::path::{Component, Prefix};
    use std::process::Stdio;
    use std::time::Duration;

    use codeforge_protocol::adapter_v1::{
        DiagnosticRequest, DiagnosticResponse, MAX_DIAGNOSE_BYTES, MAX_FRAME_BYTES,
        MAX_RESULT_BYTES, MAX_SOURCE_BYTES, Request, Response,
    };
    use codeforge_protocol::policy::{
        Authorization, GrantSource, PermissionLevel, PolicyEngine, RepositoryPolicy,
    };
    use tokio::process::{Child, Command};
    use tokio::sync::oneshot;
    use tokio::time::{Instant, timeout, timeout_at};

    const DEADLINE: Duration = Duration::from_secs(2);
    const CLEANUP_DEADLINE: Duration = Duration::from_secs(1);

    pub(super) async fn probe(grant: &Path, manifest: &Manifest) -> Result<Response> {
        let program = resolve_program(grant)?;
        let request = Request::hello(&manifest.id).map_err(|message| anyhow!(message))?;
        let mut input = serde_json::to_vec(&request)?;
        input.push(b'\n');
        if input.len() > MAX_FRAME_BYTES {
            bail!("adapter request exceeds byte limit");
        }

        let deadline = Instant::now() + DEADLINE;
        let (mut child, stdin, stdout) = spawn_adapter(&program, false)?;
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

    const FILE_ID: &str = "source";

    pub(super) async fn diagnose(
        executable: &Path,
        workspace: &Path,
        source_grant: &Path,
        file: &Path,
        manifest: &Manifest,
    ) -> Result<DiagnosticResponse> {
        let program = resolve_program(executable)?;
        let workspace = resolve_workspace(workspace)?;
        if resolve_workspace(source_grant)? != workspace {
            bail!("adapter source grant must match the exact workspace");
        }
        if codeforge_protocol::path::path_might_be_within(&workspace, &program) {
            bail!("diagnostic adapter must be installed outside the source workspace");
        }
        enforce_source_policy(&workspace, &program)?;
        let source = read_source(&workspace, file)?;
        let expected_ack = Request::hello(&manifest.id).map_err(|message| anyhow!(message))?;
        let hello = frame(
            &DiagnosticRequest::DiagnosticHello {
                adapter_id: manifest.id.clone(),
                supported_versions: vec![codeforge_protocol::adapter_v1::VERSION],
            },
            MAX_FRAME_BYTES,
        )?;
        let mut interrupt =
            tokio::signal::windows::ctrl_c().context("cannot register adapter Ctrl+C handler")?;
        let deadline = Instant::now() + DEADLINE;
        let (mut child, stdin, stdout) = spawn_adapter(&program, true)?;
        let response = complete_diagnosis(
            &mut child,
            deadline,
            interrupt.recv(),
            diagnostic_exchange(stdin, stdout, hello, &expected_ack, &source, deadline),
        )
        .await?;
        match response {
            DiagnosticResponse::ToolError { code, .. } => {
                Err(anyhow!(code).context("adapter tool error"))
            }
            response => Ok(response),
        }
    }

    async fn complete_diagnosis<T>(
        child: &mut Child,
        deadline: Instant,
        cancel: impl Future<Output = Option<()>>,
        exchange: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let result = tokio::select! {
            biased;
            signal = cancel => match signal {
                Some(()) => Err(anyhow!("adapter diagnosis cancelled")),
                None => Err(anyhow!("adapter cancellation listener stopped")),
            },
            result = timeout_at(deadline, async {
                let result = exchange.await?;
                if !child.wait().await?.success() {
                    bail!("adapter exited unsuccessfully");
                }
                Ok(result)
            }) => result.unwrap_or_else(|_| Err(anyhow!("adapter diagnosis timed out"))),
        };
        if result.is_err()
            && let Err(cleanup) = cleanup(child).await
        {
            return result.context(format!("adapter cleanup failed: {cleanup:#}"));
        }
        result
    }

    async fn diagnostic_exchange(
        mut stdin: PipeWriter,
        stdout: PipeReader,
        hello: Vec<u8>,
        expected_ack: &Request,
        source: &str,
        deadline: Instant,
    ) -> Result<DiagnosticResponse> {
        let (ack_tx, ack_rx) = oneshot::channel();
        let (source_tx, source_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(1);
        let (result_tx, result_rx) = oneshot::channel();
        // As with probe, a descendant keeping a pipe open cannot make the CLI
        // join the worker. Crucially this worker starts without any source bytes.
        std::thread::Builder::new()
            .name("adapter-diagnostic-stdio".into())
            .spawn(move || {
                let mut stdout = BufReader::new(stdout);
                let ack = (|| {
                    stdin
                        .write_all(&hello)
                        .context("adapter hello write failed")?;
                    let ack = read_frame(&mut stdout, MAX_FRAME_BYTES)?;
                    if !stdout.buffer().is_empty() {
                        bail!("unexpected adapter stdout before source request");
                    }
                    Ok(ack)
                })();
                let acknowledged = ack.is_ok();
                if ack_tx.send(ack).is_err() || !acknowledged {
                    return;
                }
                let Ok(input) = source_rx.recv() else {
                    return;
                };
                let result = (|| {
                    if Instant::now() >= deadline {
                        bail!("adapter diagnosis timed out");
                    }
                    stdin
                        .write_all(&input)
                        .context("adapter source write failed")?;
                    drop(stdin);
                    let bytes = read_frame(&mut stdout, MAX_RESULT_BYTES)?;
                    if !stdout
                        .fill_buf()
                        .context("adapter stdout failed")?
                        .is_empty()
                    {
                        bail!("unexpected adapter stdout after result");
                    }
                    Ok(bytes)
                })();
                let _ = result_tx.send(result);
            })
            .context("cannot start adapter stdio worker")?;
        let ack = ack_rx.await.context("adapter stdio worker stopped")??;
        let ack = serde_json::from_slice(&ack)
            .map_err(|_| anyhow!("invalid adapter handshake response"))?;
        expected_ack
            .validate_ack(&ack)
            .map_err(|message| anyhow!(message))?;
        // An unsolicited result sent during negotiation cannot predict this ID.
        let request_id = uuid::Uuid::new_v4().simple().to_string();
        let input = frame(
            &DiagnosticRequest::Diagnose {
                request_id: request_id.clone(),
                file_id: FILE_ID.to_owned(),
                text: source.to_owned(),
            },
            MAX_DIAGNOSE_BYTES,
        )?;
        // Yield to the biased cancellation/deadline checks before releasing
        // the payload. Dropping source_tx instead closes stdin without disclosure.
        tokio::task::yield_now().await;
        if Instant::now() >= deadline {
            bail!("adapter diagnosis timed out");
        }
        source_tx
            .send(input)
            .map_err(|_| anyhow!("adapter stdio worker stopped"))?;
        let bytes = result_rx.await.context("adapter stdio worker stopped")??;
        let response: DiagnosticResponse = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow!("invalid adapter diagnostic response"))?;
        response
            .validate(&request_id, FILE_ID, source)
            .map_err(|message| anyhow!(message))?;
        Ok(response)
    }

    fn frame(value: &impl serde::Serialize, limit: usize) -> Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec(value)?;
        bytes.push(b'\n');
        if bytes.len() > limit {
            bail!("adapter request exceeds byte limit");
        }
        Ok(bytes)
    }

    fn read_frame(stdout: &mut impl BufRead, limit: usize) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        stdout
            .take((limit + 1) as u64)
            .read_until(b'\n', &mut bytes)
            .context("adapter stdout failed")?;
        if bytes.len() > limit {
            bail!("adapter response exceeds byte limit");
        }
        if bytes.pop() != Some(b'\n') {
            bail!("adapter must emit an LF-terminated JSON line");
        }
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
        if bytes.contains(&b'\r') {
            bail!("adapter must emit exactly one JSON object per line");
        }
        Ok(bytes)
    }

    fn resolve_program(grant: &Path) -> Result<PathBuf> {
        if !is_local_absolute_exe(grant) {
            bail!("adapter launch grant must name an absolute local .exe");
        }
        let program = grant
            .canonicalize()
            .context("cannot resolve launch grant")?;
        if !is_local_absolute_exe(&program) || !program.is_file() {
            bail!("adapter launch grant must resolve to a regular local .exe");
        }
        Ok(program)
    }

    fn resolve_workspace(path: &Path) -> Result<PathBuf> {
        if !is_local_absolute(path) {
            bail!("adapter source workspace and grant must be absolute local directories");
        }
        let path = path
            .canonicalize()
            .context("cannot resolve adapter source workspace")?;
        if !is_local_absolute(&path) || !path.is_dir() {
            bail!("adapter source workspace and grant must resolve to local directories");
        }
        Ok(path)
    }

    fn enforce_source_policy(workspace: &Path, program: &Path) -> Result<()> {
        let program = program
            .to_str()
            .context("adapter program path must be UTF-8 for policy")?;
        let repository = RepositoryPolicy::load(workspace);
        // The explicit executable grant supplies the only execution authority;
        // ambient or repository grants cannot substitute for either CLI grant.
        let engine = PolicyEngine::with_authorization(Authorization::for_workspace(
            GrantSource::HostSession,
            workspace,
            [PermissionLevel::Execute],
            [program],
        ));
        for (level, program) in [
            (PermissionLevel::Read, None),
            (PermissionLevel::Analyze, None),
            (PermissionLevel::Execute, Some(program)),
        ] {
            engine.require_with_repository(workspace, level, program, Some(&repository))?;
        }
        Ok(())
    }

    fn read_source(workspace: &Path, relative: &Path) -> Result<String> {
        codeforge_protocol::path::RelativePath::parse(relative)
            .context("adapter source must be one normal relative file path")?;
        if !relative.components().all(|component| {
            matches!(component, Component::Normal(name) if name.to_str().is_some_and(|name|
                !name.ends_with(['.', ' ']) && !name.contains([':', '/', '\\'])
                    && !name.chars().any(char::is_control)))
        }) {
            bail!("adapter source must be one normal relative file path");
        }
        let target = workspace
            .join(relative)
            .canonicalize()
            .context("cannot resolve adapter source file")?;
        if !target.starts_with(workspace) || !is_local_absolute(&target) {
            bail!("adapter source resolves outside the granted workspace");
        }
        if !target.is_file() {
            bail!("adapter source must be a regular file");
        }
        const FILE_SHARE_READ: u32 = 1;
        let file = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&target)
            .context("cannot open adapter source file")?;
        // Validate the opened object, not merely a path checked before open.
        // In particular a swapped junction must not redirect the actual read.
        if final_path(&file)? != target {
            bail!("adapter source changed while opening");
        }
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_SOURCE_BYTES as u64 {
            bail!("adapter source must be a regular file within the byte limit");
        }
        let mut bytes = Vec::new();
        file.take((MAX_SOURCE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_SOURCE_BYTES {
            bail!("adapter source exceeds byte limit");
        }
        String::from_utf8(bytes).map_err(|_| anyhow!("adapter source must be UTF-8"))
    }

    fn final_path(file: &File) -> Result<PathBuf> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetFinalPathNameByHandleW(
                handle: RawHandle,
                path: *mut u16,
                len: u32,
                flags: u32,
            ) -> u32;
        }
        let mut path = vec![0; 32768];
        // SAFETY: file owns the handle; the buffer is writable for the given
        // number of UTF-16 code units. Zero flags request a normalized DOS path.
        let len =
            unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), path.as_mut_ptr(), 32768, 0) };
        if len == 0 {
            return Err(io::Error::last_os_error())
                .context("cannot verify opened adapter source path");
        }
        if len as usize >= path.len() {
            bail!("opened adapter source path exceeds limit");
        }
        Ok(std::ffi::OsString::from_wide(&path[..len as usize]).into())
    }

    fn spawn_adapter(program: &Path, diagnostic: bool) -> Result<(Child, PipeWriter, PipeReader)> {
        // Only the explicit host path reaches Command. No manifest arguments,
        // environment or workspace path are passed. This is not a sandbox.
        prevent_cli_stdio_inheritance().context("cannot protect CLI stdio handles")?;
        let (child_stdin, stdin) = io::pipe()?;
        let (stdout, child_stdout) = io::pipe()?;
        let mut command = Command::new(program);
        if diagnostic {
            // The CLI observes Ctrl+C and owns termination of the direct child.
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            command.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }
        let child = command
            .current_dir(program.parent().context("launch grant has no parent")?)
            .env_clear()
            .stdin(child_stdin)
            .stdout(child_stdout)
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("cannot start granted adapter")?;
        Ok((child, stdin, stdout))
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

    fn is_local_absolute(path: &Path) -> bool {
        path.is_absolute()
            && matches!(path.components().next(), Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    }

    fn is_local_absolute_exe(path: &Path) -> bool {
        is_local_absolute(path)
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

    #[cfg(test)]
    mod tests {
        use super::*;

        #[tokio::test]
        async fn invalid_ack_closes_stdin_without_writing_source() {
            let (adapter_in, stdin) = io::pipe().unwrap();
            let (stdout, mut adapter_out) = io::pipe().unwrap();
            let (observed_tx, observed_rx) = oneshot::channel();
            std::thread::spawn(move || {
                let mut adapter_in = BufReader::new(adapter_in);
                let hello = read_frame(&mut adapter_in, MAX_FRAME_BYTES).unwrap();
                assert_eq!(hello, b"{}");
                adapter_out.write_all(br#"{"type":"hello_ack","adapter_id":"other","version":1,"capabilities":["diagnostics"]}"#).unwrap();
                adapter_out.write_all(b"\n").unwrap();
                let mut extra = Vec::new();
                adapter_in.read_to_end(&mut extra).unwrap();
                observed_tx.send(extra).unwrap();
            });
            let deadline = Instant::now() + DEADLINE;
            let error = timeout_at(
                deadline,
                diagnostic_exchange(
                    stdin,
                    stdout,
                    b"{}\n".to_vec(),
                    &Request::hello("fixture").unwrap(),
                    "private source",
                    deadline,
                ),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert_eq!(error.to_string(), "adapter ID mismatch");
            assert!(
                timeout_at(deadline, observed_rx)
                    .await
                    .unwrap()
                    .unwrap()
                    .is_empty()
            );
        }

        #[test]
        fn diagnostic_child_for_cancellation_test() {
            if std::env::var_os("CODEFORGE_TEST_CANCELLATION_CHILD").is_some() {
                std::thread::sleep(Duration::from_secs(30));
            }
        }

        #[tokio::test]
        async fn diagnostic_cancellation_discards_pending_result_and_reaps_child() {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "adapter::windows::tests::diagnostic_child_for_cancellation_test",
                ])
                .env("CODEFORGE_TEST_CANCELLATION_CHILD", "yes")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let (send, receive) = oneshot::channel();
            let error = complete_diagnosis(
                &mut child,
                Instant::now() + DEADLINE,
                async { receive.await.ok() },
                async {
                    send.send(()).unwrap();
                    std::future::pending::<Result<()>>().await
                },
            )
            .await
            .unwrap_err();
            assert_eq!(error.to_string(), "adapter diagnosis cancelled");
            assert!(!child.try_wait().unwrap().unwrap().success());
        }
    }
}
