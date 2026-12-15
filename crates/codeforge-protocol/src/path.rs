//! Path-safety predicates shared across the engine crates.
//!
//! These rules are treated as canonical contracts rather than per-crate helpers
//! so that every write surface (workspace reads and transform applies alike)
//! rejects the same dangerous names without duplicating the logic.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

/// Returns the first Windows reserved device name (Win32 file namespace) found
/// among the normal path components, if any. On Windows a component whose stem
/// (text before the first `.`, ignoring trailing dots/spaces) is `CON`, `PRN`,
/// `AUX`, `NUL`, `COM0`-`COM9` or `LPT0`-`LPT9` resolves to the device rather
/// than a regular file, so a write can silently target hardware instead of a
/// workspace file.
///
/// Detection is deliberately platform-independent so callers can unit-test it on
/// every host; enforcement is gated to Windows by each consumer, because these
/// names are ordinary files on Unix.
pub fn windows_reserved_device_name(path: &Path) -> Option<String> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(name) => reserved_component_stem(name),
            _ => None,
        })
        .next()
}

fn reserved_component_stem(name: &OsStr) -> Option<String> {
    let raw = name.to_string_lossy();
    let trimmed = raw.trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    let stem = trimmed.split('.').next().unwrap_or("");
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return Some(upper);
    }
    if upper.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && upper.as_bytes()[3].is_ascii_digit()
    {
        return Some(upper);
    }
    None
}

/// Returns whether `path` is `root` itself or lives underneath it, comparing
/// path components rather than bytes.
///
/// Byte/`Path::starts_with` comparison is not enough here: on Windows the same
/// directory can be spelled with a different drive-letter case, and a naive
/// string prefix also matches sibling directories that merely share a name
/// prefix (`C:\ws` would accept `C:\ws-evil`).
///
/// A `..` component in either argument defeats component comparison without
/// normalizing, so it fails closed: callers are expected to pass canonicalized
/// paths, and an unnormalized one is treated as outside the boundary.
pub fn path_within(root: &Path, path: &Path) -> bool {
    components_within(root, path, PrefixSpelling::Strict)
}

/// Conservative variant of [`path_within`] for boundaries where reporting a path
/// as *outside* would **open** access instead of closing it.
///
/// The only difference is that the Windows verbatim (`\\?\`) and plain spellings
/// of one location count as the same. A caller that canonicalized its root but
/// holds a document path `canonicalize` could not resolve — the file does not
/// exist yet — would otherwise be told the document lies outside a root that
/// plainly contains it. Every other rejection still holds: `..`, sibling
/// directories that merely share a string prefix, and ancestors are all reported
/// as outside.
///
/// The strict comparison stays fail-closed for grant matching (ADR-0006 records
/// that an uncanonicalized workspace authorizes nothing), so this predicate
/// exists solely where a false negative would grant authority rather than deny
/// it, such as treating a trusted document inside the analyzed workspace as
/// repository content.
pub fn path_might_be_within(root: &Path, path: &Path) -> bool {
    components_within(root, path, PrefixSpelling::AnyForm)
}

#[derive(Clone, Copy)]
enum PrefixSpelling {
    /// Only identically spelled prefixes match.
    Strict,
    /// Verbatim and plain spellings of one location match.
    AnyForm,
}

fn components_within(root: &Path, path: &Path, spelling: PrefixSpelling) -> bool {
    let path_components = significant_components(path);
    if path_components
        .iter()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return false;
    }
    let mut root_components = significant_components(root).into_iter();
    for component in &path_components {
        match root_components.next() {
            None => return true,
            Some(ancestor) => {
                if !component_eq(&ancestor, component, spelling) {
                    return false;
                }
            }
        }
    }
    // `path` is shorter than `root` and matched so far, so it is an ancestor
    // rather than a descendant; only an exactly equal path is "within".
    root_components.next().is_none()
}

fn significant_components(path: &Path) -> Vec<Component<'_>> {
    path.components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect()
}

fn component_eq(left: &Component<'_>, right: &Component<'_>, spelling: PrefixSpelling) -> bool {
    match (left, right) {
        (Component::Prefix(left), Component::Prefix(right)) => {
            prefix_eq(left.kind(), right.kind(), spelling)
        }
        (Component::RootDir, Component::RootDir) => true,
        (Component::CurDir, Component::CurDir) => true,
        (Component::ParentDir, Component::ParentDir) => true,
        (Component::Normal(left), Component::Normal(right)) => os_eq(left, right),
        _ => false,
    }
}

/// Drive-letter and UNC-host spelling are case-insensitive on Windows.
///
/// Under [`PrefixSpelling::Strict`] a verbatim (`\\?\`) prefix never matches the
/// plain spelling of the same drive, so an uncanonicalized path stays outside a
/// canonicalized root. Under [`PrefixSpelling::AnyForm`] both are reduced to the
/// plain spelling first, because they denote one location once the path has been
/// canonicalized.
fn prefix_eq(
    left: std::path::Prefix<'_>,
    right: std::path::Prefix<'_>,
    spelling: PrefixSpelling,
) -> bool {
    use std::path::Prefix;
    let (left, right) = match spelling {
        PrefixSpelling::Strict => (left, right),
        PrefixSpelling::AnyForm => (plain_form(left), plain_form(right)),
    };
    match (left, right) {
        (Prefix::Disk(a), Prefix::Disk(b)) | (Prefix::VerbatimDisk(a), Prefix::VerbatimDisk(b)) => {
            a.eq_ignore_ascii_case(&b)
        }
        (Prefix::UNC(sa, ca), Prefix::UNC(sb, cb))
        | (Prefix::VerbatimUNC(sa, ca), Prefix::VerbatimUNC(sb, cb)) => {
            os_eq(sa, sb) && os_eq(ca, cb)
        }
        _ => false,
    }
}

fn plain_form(prefix: std::path::Prefix<'_>) -> std::path::Prefix<'_> {
    use std::path::Prefix;
    match prefix {
        Prefix::VerbatimDisk(drive) => Prefix::Disk(drive),
        Prefix::VerbatimUNC(server, share) => Prefix::UNC(server, share),
        other => other,
    }
}

fn os_eq(left: &OsStr, right: &OsStr) -> bool {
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

/// Whether two program designators name the same executable.
///
/// Grants in the command allow-list are keyed by the exact string handed to
/// `Command::new`, which different construction sites spell differently for one
/// and the same file: `find_executable` yields a resolved absolute path, a
/// repository policy typically names a bare tool. This unifies only *spellings*
/// (drive prefix form, separators, Windows case, a present or absent `.exe`) and
/// never a bare name with a path — a bare grant authorizes whatever `PATH`
/// resolves at spawn time, which is a different authority. No filesystem access:
/// the decision must stay reproducible from the authorization snapshot.
pub fn same_program(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    let left = Path::new(left);
    let right = Path::new(right);
    if left.is_absolute() != right.is_absolute() {
        return false;
    }
    #[cfg(windows)]
    let (left, right) = (without_exe(left), without_exe(right));
    let mut left = left.components();
    let mut right = right.components();
    loop {
        match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) => {
                if !component_eq(&a, &b, PrefixSpelling::AnyForm) {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

/// Whether a repository allow-list entry names the tool that `program` runs.
///
/// A repository entry can only narrow a ceiling the host already opened, and it
/// states which *tool* the repository expects rather than which executable file
/// the operator authorizes. So an absolute entry keeps the exact-file rule of
/// [`same_program`], while a bare or plainly relative entry also matches the
/// trailing components of a resolved path (`cargo` covers
/// `D:\apps\tools\cargo\bin\cargo.exe`). An entry containing `.` or `..` locates a
/// file inside the tree and never stands in for a resolved tool. No filesystem
/// access, and no widening of the host boundary: the repository list is consulted
/// only after the trusted grant has admitted the program.
pub fn program_matches_designation(entry: &str, program: &str) -> bool {
    if same_program(entry, program) {
        return true;
    }
    let entry = Path::new(entry);
    if entry.is_absolute() {
        return false;
    }
    let entry = stripped_extension(entry);
    let entry_parts: Vec<_> = entry.components().collect();
    if entry_parts.is_empty()
        || entry_parts
            .iter()
            .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
    {
        return false;
    }
    let program = stripped_extension(Path::new(program));
    let program_parts: Vec<_> = program.components().collect();
    let Some(offset) = program_parts.len().checked_sub(entry_parts.len()) else {
        return false;
    };
    entry_parts
        .iter()
        .zip(&program_parts[offset..])
        .all(|(entry, actual)| component_eq(entry, actual, PrefixSpelling::AnyForm))
}

/// Windows-side extension stripping for the program comparisons (see
/// [`same_program`]).
#[cfg(not(windows))]
fn stripped_extension(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// Drops a trailing `.exe`, where `CreateProcess` would complete the name itself.
#[cfg(windows)]
fn stripped_extension(path: &Path) -> PathBuf {
    without_exe(path)
}

/// Drops a trailing `.exe` so `CreateProcess`'s own completion is not turned into
/// a different program by the allow-list.
#[cfg(windows)]
fn without_exe(path: &Path) -> PathBuf {
    let Some(name) = path.file_name() else {
        return path.to_path_buf();
    };
    let text = name.to_string_lossy();
    if !text.to_ascii_lowercase().ends_with(".exe") {
        return path.to_path_buf();
    }
    let stem = &text[..text.len() - 4];
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(stem),
        _ => PathBuf::from(stem),
    }
}

/// Why a path could not be bound into a workspace.
///
/// Kept separate from each crate's error type so the boundary rule has one
/// vocabulary; `codeforge-workspace` and `codeforge-transform` map it onto the
/// error kinds their public APIs already publish.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PathBoundary {
    /// Names something outside the root: an absolute path, a `..` component, or a
    /// resolved location that is not underneath the root.
    #[error("path escapes the workspace: {0:?}")]
    Outside(PathBuf),
    /// Not a usable relative target: empty, a `.` component, or a component the
    /// host filesystem cannot represent.
    #[error("not a usable workspace-relative path: {0:?}")]
    InvalidRelative(PathBuf),
    #[error("path uses a Windows reserved device name ({name}): {path:?}")]
    ReservedName { name: String, path: PathBuf },
    /// The target could not be resolved at all, so containment is unknowable.
    #[error("path cannot be resolved inside the workspace: {path:?} ({reason})")]
    Unresolvable { path: PathBuf, reason: String },
}

/// Rejects a Windows reserved device name only where it is actually dangerous.
///
/// On Windows such a name resolves to a device rather than a file, so the write
/// must be blocked; on Unix the same names are ordinary files and must stay
/// writable. The detector still runs on non-Windows builds with the result
/// discarded, so the platform-independent rule stays compiled and exercised on
/// every host rather than only on the Windows runner.
fn enforce_reserved_names(path: &Path) -> Result<(), PathBoundary> {
    // Deliberately Windows-only: on unix `CON` and `com1.c` are ordinary, legal
    // filenames, and rejecting them would remove the ability to write them.
    #[cfg(windows)]
    {
        if let Some(name) = windows_reserved_device_name(path) {
            return Err(PathBoundary::ReservedName {
                name,
                path: path.to_path_buf(),
            });
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
    Ok(())
}

/// A validated workspace-relative path: a non-empty sequence of ordinary
/// component names, with no root, prefix and no `..` (ADR-0013 decision 5).
///
/// This is the type for text that arrives from an untrusted document — a history
/// record, an evidence manifest, a cache entry. Validation happens once, in
/// [`RelativePath::parse`], so every later use is known to be lexical, relative,
/// and free of the traversal components that make containment unjudgeable.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelativePath {
    components: Vec<std::ffi::OsString>,
}

impl RelativePath {
    /// Parses `path` as a workspace-relative target.
    ///
    /// Absolute input is reported as [`PathBoundary::Outside`] rather than as a
    /// syntax error: a caller that expected a relative name and received
    /// `E:\other\x.rs` is being told about an escape, not about grammar.
    pub fn parse(path: &Path) -> Result<Self, PathBoundary> {
        enforce_reserved_names(path)?;
        let mut components = Vec::new();
        for component in path.components() {
            match component {
                Component::Normal(name) => {
                    let text = name.to_string_lossy();
                    // A NUL cannot reach the filesystem through `std`, and `:` is
                    // either an alternate-data-stream separator or a drive residue
                    // on Windows. On Unix `:` is an ordinary filename character, so
                    // rejecting it there would refuse real files for no gain.
                    let rejected = text.contains('\0') || (cfg!(windows) && text.contains(':'));
                    if rejected {
                        return Err(PathBoundary::InvalidRelative(path.to_path_buf()));
                    }
                    components.push(name.to_os_string());
                }
                Component::ParentDir | Component::Prefix(_) | Component::RootDir => {
                    return Err(PathBoundary::Outside(path.to_path_buf()));
                }
                // `Path::components` already drops interior `.`, so a leading one is
                // treated the same way rather than becoming a new rejection.
                Component::CurDir => continue,
            }
        }
        if components.is_empty() {
            return Err(PathBoundary::InvalidRelative(path.to_path_buf()));
        }
        Ok(Self { components })
    }

    /// The validated component names, in order.
    pub fn components(&self) -> &[std::ffi::OsString] {
        &self.components
    }

    /// The target expressed with the host separator, for joining onto a root.
    pub fn to_pathbuf(&self) -> PathBuf {
        self.components.iter().collect()
    }
}

impl std::fmt::Debug for RelativePath {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("RelativePath")
            .field(&self.to_pathbuf())
            .finish()
    }
}

impl std::fmt::Display for RelativePath {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.to_pathbuf().display())
    }
}

/// Serializes as the plain string the field used to hold, so on-disk JSON and
/// MCP wire formats stay byte-for-byte identical (ADR-0013 decision 5).
impl serde::Serialize for RelativePath {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_pathbuf().to_string_lossy())
    }
}

impl<'de> serde::Deserialize<'de> for RelativePath {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let text = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(Path::new(&text)).map_err(serde::de::Error::custom)
    }
}

/// Strips `root` from `path` and returns the remainder as a validated relative
/// path. `None` means either that `path` is not underneath `root` or that it
/// **is** `root`, which has no relative form.
///
/// Single implementation of the "relative form of a workspace path" rule,
/// replacing the per-crate copies in `codeforge-workspace` and
/// `codeforge-transform` (ADR-0013 decision 2).
pub fn relative_within(root: &Path, path: &Path) -> Option<RelativePath> {
    if !path_within(root, path) {
        return None;
    }
    let depth = significant_components(root).len();
    let mut tail = PathBuf::new();
    for component in significant_components(path).into_iter().skip(depth) {
        match component {
            Component::Normal(name) => tail.push(name),
            _ => return None,
        }
    }
    RelativePath::parse(&tail).ok()
}

/// A path that has been shown to live inside one specific workspace root.
///
/// The point of this type is not to wrap `PathBuf`, it is to make the boundary
/// decision visible in a signature: a function that takes `&WorkspacePath`
/// cannot be handed a path that nobody checked (ADR-0013 decision 3).
///
/// There is exactly one way to build it — [`WorkspacePath::bind`] — and it
/// deliberately has no `From<PathBuf>`, `FromStr`, `Deserialize`, public fields
/// or `Deref<Target = Path>`. `Deref` in particular would let any caller
/// `join()` its way back to a bare `PathBuf` and reduce "unforgeable" to a
/// convention.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorkspacePath {
    root: PathBuf,
    absolute: PathBuf,
    relative: Option<RelativePath>,
}

impl WorkspacePath {
    /// Resolves `candidate` against `root` and proves it is inside.
    ///
    /// Order matters and is the order `WorkspaceManager::resolve_checked` already
    /// used: reject a reserved device name, resolve the root, join relative input onto
    /// it, canonicalize the target (so symlinks and `..` are settled by the OS rather
    /// than by us), then re-check containment on the resolved value. Both sides of that
    /// comparison are resolved spellings; [`WorkspacePath::root`] returns the resolved
    /// root, not the spelling the caller passed. A path that cannot be resolved is
    /// reported as [`PathBoundary::Unresolvable`] rather than as inside or outside —
    /// containment is unknowable without it.
    pub fn bind(root: &Path, candidate: &Path) -> Result<Self, PathBoundary> {
        enforce_reserved_names(candidate)?;
        // The root has to be resolved too, not just the candidate. Containment below
        // compares two spellings, and on Windows `canonicalize` yields the verbatim
        // form (`\\?\D:\ws\f`) while a caller typically holds the plain one (`D:\ws`);
        // leaving the root unresolved would report *every* ordinary path as escaping and
        // only accidentally reject the real escapes. Resolving it also means a root
        // reached through a symlink is judged as the directory the OS resolves it to.
        let root = root
            .canonicalize()
            .map_err(|error| PathBoundary::Unresolvable {
                path: root.to_path_buf(),
                reason: format!("workspace root: {error}"),
            })?;
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            root.join(candidate)
        };
        let absolute = joined
            .canonicalize()
            .map_err(|error| PathBoundary::Unresolvable {
                path: candidate.to_path_buf(),
                reason: error.to_string(),
            })?;
        if !path_within(&root, &absolute) {
            return Err(PathBoundary::Outside(candidate.to_path_buf()));
        }
        let relative = relative_within(&root, &absolute);
        Ok(Self {
            root,
            absolute,
            relative,
        })
    }

    /// Binds a target that does not exist yet, from already-validated text.
    ///
    /// Deliberately does **not** canonicalize: canonicalizing a path to be created
    /// always fails, so using [`WorkspacePath::bind`] as the gate for a new
    /// artifact would turn every normal write into a refusal (ADR-0013 decision 4).
    /// What makes this safe at a write site is the combination with the checks the
    /// writer already does — a link-ancestor walk, `create_new` on the temporary
    /// file, a read-back comparison, then rename. It does not close the window
    /// between binding and opening; that is ADR-0010's unresolved TOCTOU item, and
    /// introducing this type does not claim otherwise.
    pub fn bind_pending(root: &Path, relative: &RelativePath) -> Result<Self, PathBoundary> {
        let absolute = root.join(relative.to_pathbuf());
        if !path_within(root, &absolute) {
            return Err(PathBoundary::Outside(relative.to_pathbuf()));
        }
        Ok(Self {
            root: root.to_path_buf(),
            absolute,
            relative: Some(relative.clone()),
        })
    }

    /// The workspace root this path was bound against.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The resolved location inside [`WorkspacePath::root`].
    pub fn absolute(&self) -> &Path {
        &self.absolute
    }

    /// The location relative to the root. `None` only when this path **is** the
    /// root, which has no relative form.
    pub fn relative(&self) -> Option<&RelativePath> {
        self.relative.as_ref()
    }

    pub fn is_workspace_root(&self) -> bool {
        self.relative.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PathBoundary, RelativePath, WorkspacePath, path_might_be_within, path_within,
        program_matches_designation, relative_within, same_program, windows_reserved_device_name,
    };
    use std::path::{Path, PathBuf};

    #[test]
    fn path_within_requires_component_boundaries() {
        assert!(path_within(Path::new("/ws"), Path::new("/ws")));
        assert!(path_within(Path::new("/ws"), Path::new("/ws/src/main.rs")));
        assert!(
            !path_within(Path::new("/ws"), Path::new("/ws-evil")),
            "a sibling that only shares a string prefix is not inside the root"
        );
        assert!(!path_within(Path::new("/ws/src"), Path::new("/ws")));
        assert!(!path_within(Path::new("/ws"), Path::new("/other/src")));
        let escaped = Path::new("/ws").join("..").join("other").join("x");
        assert!(!path_within(Path::new("/ws"), &escaped));
    }

    #[test]
    fn conservative_containment_rejects_everything_strict_rejects() {
        assert!(path_might_be_within(Path::new("/ws"), Path::new("/ws")));
        assert!(path_might_be_within(
            Path::new("/ws"),
            Path::new("/ws/src/main.rs")
        ));
        assert!(
            !path_might_be_within(Path::new("/ws"), Path::new("/ws-evil")),
            "a sibling that only shares a string prefix is not inside the root"
        );
        assert!(!path_might_be_within(
            Path::new("/ws/src"),
            Path::new("/ws")
        ));
        assert!(!path_might_be_within(
            Path::new("/ws"),
            Path::new("/other/src")
        ));
        let escaped = Path::new("/ws").join("..").join("other").join("x");
        assert!(!path_might_be_within(Path::new("/ws"), &escaped));
    }

    /// The strict comparison stays fail-closed for grant matching (ADR-0006), so
    /// the two predicates must differ on prefix spelling and on nothing else.
    #[cfg(windows)]
    #[test]
    fn only_prefix_spelling_differs_between_the_two_predicates() {
        let canonical_root = Path::new(r"\\?\D:\ws");
        let plain_document = Path::new(r"D:\ws\trusted.toml");
        assert!(
            path_might_be_within(canonical_root, plain_document),
            "a document the root plainly contains must be reported as inside it"
        );
        assert!(
            !path_within(canonical_root, plain_document),
            "strict comparison keeps failing closed on mixed spelling"
        );
        assert!(path_within(
            canonical_root,
            Path::new(r"\\?\D:\ws\trusted.toml")
        ));
        assert!(
            !path_might_be_within(canonical_root, Path::new(r"\\?\D:\ws-evil\x")),
            "the conservative predicate must still reject sibling directories"
        );
        assert!(path_might_be_within(
            Path::new(r"\\?\UNC\host\share"),
            Path::new(r"\\host\share\src\x.rs")
        ));
        assert!(!path_might_be_within(
            Path::new(r"\\?\D:\ws"),
            Path::new(r"E:\ws\trusted.toml")
        ));
    }

    #[test]
    fn detects_windows_reserved_device_names() {
        for reserved in [
            "CON",
            "con",
            "PRN",
            "Aux",
            "NUL",
            "nul.log",
            "COM1",
            "com9",
            "LPT1",
            "COM0",
            "LPT0",
            "CON.txt",
            "CON.tar.gz",
            "CON ",
            "CON.",
            "src/CON.txt",
            "a/b/NUL",
        ] {
            assert!(
                windows_reserved_device_name(Path::new(reserved)).is_some(),
                "expected a reserved device name in {reserved:?}"
            );
        }
        assert_eq!(
            windows_reserved_device_name(Path::new("src/CON.txt")).as_deref(),
            Some("CON")
        );
        assert_eq!(
            windows_reserved_device_name(Path::new("COM1.tar.gz")).as_deref(),
            Some("COM1")
        );
    }

    #[test]
    fn ignores_ordinary_and_non_windows_names() {
        for safe in [
            "config.txt",
            "console",
            "COM10",
            "LPT10",
            "COMA",
            "AUX47",
            "nulled.c",
            "com1x",
            "report",
            "src",
            "N",
            "COM",
            "LPT",
            "PRNOUNCE",
            "CONX",
            "COM 1",
            "",
            "a/b/c.txt",
        ] {
            assert!(
                windows_reserved_device_name(Path::new(safe)).is_none(),
                "unexpectedly flagged {safe:?} as a reserved device name"
            );
        }
    }

    #[test]
    fn relative_path_accepts_only_ordinary_relative_components() {
        let parsed = RelativePath::parse(Path::new("src/../x")).expect_err("`..` is not relative");
        assert!(matches!(parsed, PathBoundary::Outside(_)));
        for escaped in ["/etc/passwd", "../escape", "a/../b"] {
            assert!(
                matches!(
                    RelativePath::parse(Path::new(escaped)),
                    Err(PathBoundary::Outside(_))
                ),
                "{escaped:?} must be reported as an escape"
            );
        }
        #[cfg(windows)]
        {
            assert!(
                matches!(
                    RelativePath::parse(Path::new(r"C:\windows\notepad.exe")),
                    Err(PathBoundary::Outside(_))
                ),
                "a drive-absolute path is an escape, not a relative target"
            );
        }
        for empty in ["", "."] {
            assert!(
                matches!(
                    RelativePath::parse(Path::new(empty)),
                    Err(PathBoundary::InvalidRelative(_))
                ),
                "{empty:?} names the root, not a target"
            );
        }
        // A `.` is a no-op in every position, so it is normalized away instead of
        // turning a previously accepted target into a refusal.
        for noisy in ["./src", "a/./b", "src/."] {
            let parsed = RelativePath::parse(Path::new(noisy))
                .unwrap_or_else(|error| panic!("{noisy:?} rejected: {error:?}"));
            assert!(
                !parsed.to_pathbuf().to_string_lossy().contains('.'),
                "{noisy:?} kept a `.` component: {parsed:?}"
            );
        }
        assert_eq!(
            RelativePath::parse(Path::new("./src")).expect("parse"),
            RelativePath::parse(Path::new("src")).expect("parse")
        );
        assert_eq!(
            RelativePath::parse(Path::new(".codeforge/evidence/bundle.json"))
                .expect("parse")
                .to_pathbuf()
                .to_string_lossy()
                .replace('\\', "/"),
            ".codeforge/evidence/bundle.json"
        );
    }

    #[test]
    fn relative_path_round_trips_as_the_plain_string() {
        let relative = RelativePath::parse(Path::new("history/txn.json")).expect("parse");
        let encoded = serde_json::to_string(&relative).expect("serialize");
        assert_eq!(
            encoded,
            format!("{:?}", relative.to_pathbuf().to_string_lossy()),
            "the JSON must look exactly like the PathBuf string this field used to hold"
        );
        let decoded: RelativePath = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, relative);
        assert!(
            serde_json::from_str::<RelativePath>("\"../outside\"").is_err(),
            "deserialization must not be a way to smuggle a traversal in"
        );
    }

    #[cfg(windows)]
    #[test]
    fn relative_path_rejects_reserved_names_and_colons_on_windows() {
        assert!(matches!(
            RelativePath::parse(Path::new("src/CON.txt")),
            Err(PathBoundary::ReservedName { name, .. }) if name == "CON"
        ));
        assert!(matches!(
            RelativePath::parse(Path::new("src/evil:stream")),
            Err(PathBoundary::InvalidRelative(_))
        ));
    }

    #[cfg(not(windows))]
    #[test]
    fn relative_path_keeps_unix_legal_names_on_unix() {
        // `CON` and `a:b` are ordinary filenames here; the reserved-name and colon
        // rules are Windows-only, and refusing them on Unix would break real files.
        assert!(RelativePath::parse(Path::new("src/com1.c")).is_ok());
        assert!(RelativePath::parse(Path::new("src/a:b")).is_ok());
        assert!(
            RelativePath::parse(Path::new("src/NUL")).is_ok(),
            "the reserved-name rule is enforced on Windows only"
        );
    }

    #[test]
    fn relative_within_strips_only_a_contained_path() {
        let root = Path::new("/workspace");
        assert_eq!(
            relative_within(root, Path::new("/workspace/src/main.rs"))
                .expect("relative")
                .to_pathbuf()
                .to_string_lossy()
                .replace('\\', "/"),
            "src/main.rs"
        );
        assert!(
            relative_within(root, Path::new("/workspace")).is_none(),
            "the root itself has no relative form"
        );
        assert!(relative_within(root, Path::new("/workspace-evil/x")).is_none());
        assert!(relative_within(root, Path::new("/other/x")).is_none());
        assert!(
            relative_within(root, Path::new("/workspace/../etc/x")).is_none(),
            "a lexical `..` is never reported as inside"
        );
    }

    #[test]
    fn bind_requires_an_existing_target_inside_the_root() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(&root).expect("root");
        std::fs::write(root.join("inside.txt"), "inside").expect("write");
        std::fs::write(temp.path().join("outside.txt"), "outside").expect("write");
        let root = root.canonicalize().expect("canonical root");

        let bound = WorkspacePath::bind(&root, Path::new("inside.txt")).expect("bind");
        assert_eq!(bound.absolute(), &root.join("inside.txt"));
        assert_eq!(bound.root(), &root);
        assert_eq!(
            bound.relative().expect("relative").to_pathbuf(),
            PathBuf::from("inside.txt")
        );
        assert_eq!(
            WorkspacePath::bind(&root, &root.join("inside.txt")).expect("absolute bind"),
            bound,
            "an absolute spelling of the same file binds identically"
        );

        assert!(matches!(
            WorkspacePath::bind(&root, Path::new("../outside.txt")),
            Err(PathBoundary::Outside(_))
        ));
        assert!(matches!(
            WorkspacePath::bind(
                &root,
                &temp
                    .path()
                    .join("outside.txt")
                    .canonicalize()
                    .expect("canon")
            ),
            Err(PathBoundary::Outside(_))
        ));
        assert!(
            matches!(
                WorkspacePath::bind(&root, &root.join("missing.txt")),
                Err(PathBoundary::Unresolvable { .. })
            ),
            "an unresolvable target cannot be judged for containment"
        );
    }

    /// The root reaches `bind` uncanonicalized from CLI and MCP arguments, so the
    /// containment check cannot assume the caller spelled it the way `canonicalize`
    /// would. On Windows those two spellings differ by a verbatim prefix, and comparing
    /// a plain root against a resolved target reports **every** ordinary path as
    /// escaping — a boundary that refuses everything still looks green in a log.
    #[test]
    fn binding_resolves_a_root_the_caller_spelled_plainly() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(&root).expect("root");
        std::fs::write(root.join("inside.txt"), "inside").expect("write");
        std::fs::write(temp.path().join("outside.txt"), "outside").expect("write");
        let canonical = root.canonicalize().expect("canonical root");

        let plain = WorkspacePath::bind(&root, Path::new("inside.txt")).expect("plain root binds");
        assert_eq!(
            plain,
            WorkspacePath::bind(&canonical, Path::new("inside.txt")).expect("canonical root binds"),
            "the caller's spelling of the root is not part of the bound identity"
        );
        assert_eq!(plain.root(), &canonical);
        assert_eq!(
            plain.relative().expect("relative").to_pathbuf(),
            PathBuf::from("inside.txt")
        );
        assert!(
            plain.absolute().exists(),
            "the bound path is the resolved location, not the joined guess"
        );
        assert!(matches!(
            WorkspacePath::bind(&root, Path::new("../outside.txt")),
            Err(PathBoundary::Outside(_))
        ));
    }

    #[test]
    fn binding_the_root_yields_no_relative_form() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().canonicalize().expect("canonical root");
        let bound = WorkspacePath::bind(&root, &root).expect("bind root");
        assert!(bound.is_workspace_root());
        assert_eq!(bound.absolute(), &root);
    }

    #[test]
    fn bind_pending_resolves_without_touching_the_filesystem() {
        let root = Path::new("/workspace");
        let relative = RelativePath::parse(Path::new(".codeforge/evidence/new.json")).expect("rel");
        let bound = WorkspacePath::bind_pending(root, &relative).expect("bind pending");
        assert!(
            !bound.absolute().exists(),
            "a pending target is lexical by construction"
        );
        assert_eq!(bound.relative(), Some(&relative));
        assert_eq!(bound.root(), root);
    }

    #[cfg(windows)]
    #[test]
    fn same_program_ignores_windows_spelling_variants() {
        let canonical = r"D:\apps\tools\cargo\bin\cargo.exe";
        for spelling in [
            r"\\?\D:\apps\tools\cargo\bin\cargo.exe",
            r"\\?\D:\apps\tools\cargo\bin\cargo",
            "D:/apps/tools/cargo/bin/CARGO.EXE",
            r"D:\APPS\Tools\Cargo\Bin\cargo",
            r"D:\apps\tools\cargo\bin\.\cargo.exe",
        ] {
            assert!(
                same_program(canonical, spelling),
                "{canonical} and {spelling} name one executable"
            );
        }
        assert!(same_program("rustfmt", "RUSTFMT"));
        assert!(!same_program(canonical, r"D:\other\cargo.exe"));
        assert!(!same_program(
            canonical,
            r"\\?\E:\apps\tools\cargo\bin\cargo.exe"
        ));
        assert!(
            !same_program("rustfmt", canonical),
            "a bare name authorizes PATH resolution, not one resolved file"
        );
        assert!(
            !same_program("./cargo", "cargo"),
            "a leading current directory is a different designation"
        );
    }

    #[cfg(unix)]
    #[test]
    fn same_program_keeps_unix_case_and_extension_meaningful() {
        assert!(same_program("/usr/bin/cargo", "/usr/bin/cargo"));
        assert!(same_program("/usr/bin/./cargo", "/usr/bin/cargo"));
        assert!(!same_program("/usr/bin/cargo", "/usr/bin/CARGO"));
        assert!(!same_program("/usr/bin/cargo", "/usr/bin/cargo.exe"));
        assert!(!same_program("/usr/bin/cargo", "/usr/local/bin/cargo"));
        assert!(!same_program("cargo", "/usr/bin/cargo"));
        assert!(!same_program("./cargo", "cargo"));
    }

    #[cfg(windows)]
    #[test]
    fn designation_entry_covers_a_resolved_program_on_windows() {
        let canonical = r"D:\apps\tools\cargo\bin\cargo.exe";
        for entry in [
            "cargo",
            "CARGO.EXE",
            r"bin\cargo.exe",
            r"cargo\bin\cargo",
            "cargo.exe",
        ] {
            assert!(
                program_matches_designation(entry, canonical),
                "{entry} states the tool that {canonical} resolves to"
            );
        }
        assert!(program_matches_designation(
            "cargo",
            r"\\?\D:\apps\tools\cargo\bin\CARGO"
        ));
        for entry in [
            "rustfmt",
            r"D:\other\cargo.exe",
            "./cargo",
            r"..\bin\cargo",
            "",
        ] {
            assert!(
                !program_matches_designation(entry, canonical),
                "{entry} does not name the tool behind {canonical}"
            );
        }
        assert!(
            !program_matches_designation(canonical, "cargo"),
            "an absolute repository entry never stands in for a PATH-resolved bare spawn"
        );
        assert!(!program_matches_designation(
            "cargo",
            r"D:\cargo\bin\rustfmt.exe"
        ));
    }

    #[cfg(unix)]
    #[test]
    fn designation_entry_matches_trailing_unix_components() {
        assert!(program_matches_designation("cargo", "/usr/local/bin/cargo"));
        assert!(program_matches_designation(
            "bin/cargo",
            "/usr/local/bin/cargo"
        ));
        assert!(program_matches_designation("cargo", "/opt/cargo"));
        assert!(!program_matches_designation(
            "Cargo",
            "/usr/local/bin/cargo"
        ));
        assert!(!program_matches_designation(
            "cargo.exe",
            "/usr/local/bin/cargo"
        ));
        assert!(!program_matches_designation(
            "./cargo",
            "/usr/local/bin/cargo"
        ));
        assert!(!program_matches_designation(
            "/usr/bin/cargo",
            "/usr/local/bin/cargo"
        ));
        assert!(!program_matches_designation(
            "/usr/local/bin/cargo",
            "cargo"
        ));
    }
}
