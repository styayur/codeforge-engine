//! Path-safety predicates shared across the engine crates.
//!
//! These rules are treated as canonical contracts rather than per-crate helpers
//! so that every write surface (workspace reads and transform applies alike)
//! rejects the same dangerous names without duplicating the logic.

use std::ffi::OsStr;
use std::path::{Component, Path};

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

#[cfg(test)]
mod tests {
    use super::{path_might_be_within, path_within, windows_reserved_device_name};
    use std::path::Path;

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
}
