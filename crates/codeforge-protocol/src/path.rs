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
                if !component_eq(&ancestor, component) {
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

fn component_eq(left: &Component<'_>, right: &Component<'_>) -> bool {
    match (left, right) {
        (Component::Prefix(left), Component::Prefix(right)) => prefix_eq(left.kind(), right.kind()),
        (Component::RootDir, Component::RootDir) => true,
        (Component::CurDir, Component::CurDir) => true,
        (Component::ParentDir, Component::ParentDir) => true,
        (Component::Normal(left), Component::Normal(right)) => os_eq(left, right),
        _ => false,
    }
}

/// Drive-letter and UNC-host spelling are case-insensitive on Windows, and a
/// verbatim (`\\?\`) prefix denotes the same location as its plain form once the
/// path has been canonicalized.
fn prefix_eq(left: std::path::Prefix<'_>, right: std::path::Prefix<'_>) -> bool {
    use std::path::Prefix;
    if left == right {
        return true;
    }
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
    use super::{path_within, windows_reserved_device_name};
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
