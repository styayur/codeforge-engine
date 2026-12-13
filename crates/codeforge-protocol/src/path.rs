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

#[cfg(test)]
mod tests {
    use super::windows_reserved_device_name;
    use std::path::Path;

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
