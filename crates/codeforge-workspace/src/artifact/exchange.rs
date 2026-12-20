//! Replacement that keeps the displaced object available for inspection.
//! Never fall back to an unconditional rename.
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Exchange two existing regular files in the same bound workspace directory.
/// The caller must own the workspace lock and retain the returned path until
/// it has verified exactly which bytes were displaced.
pub fn exchange(root: &Path, path: &Path, replacement: &Path) -> io::Result<PathBuf> {
    if path == replacement || path.parent() != replacement.parent() {
        return Err(io::Error::other("expected distinct sibling files"));
    }
    for file in [path, replacement] {
        super::reject_links(root, file)?;
        if !fs::symlink_metadata(file)?.is_file() {
            return Err(io::Error::other("replacement requires regular files"));
        }
    }
    platform_exchange(path, replacement)
}

#[cfg(target_os = "linux")]
fn platform_exchange(path: &Path, replacement: &Path) -> io::Result<PathBuf> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" {
        fn renameat2(
            oldfd: i32,
            old: *const std::ffi::c_char,
            newfd: i32,
            new: *const std::ffi::c_char,
            flags: u32,
        ) -> i32;
    }
    let old = CString::new(path.as_os_str().as_bytes())?;
    let new = CString::new(replacement.as_os_str().as_bytes())?;
    // SAFETY: live, NUL-terminated paths. AT_FDCWD and RENAME_EXCHANGE.
    if unsafe { renameat2(-100, old.as_ptr(), -100, new.as_ptr(), 2) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(replacement.to_path_buf())
}

#[cfg(windows)]
fn platform_exchange(path: &Path, replacement: &Path) -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReplaceFileW(
            replaced: *const u16,
            replacement: *const u16,
            backup: *const u16,
            flags: u32,
            exclude: *mut std::ffi::c_void,
            reserved: *mut std::ffi::c_void,
        ) -> i32;
    }
    let backup = path.with_file_name(format!(".ergondesu-{}.displaced", uuid::Uuid::new_v4()));
    let wide = |p: &Path| {
        p.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<u16>>()
    };
    let (old, new, prior) = (wide(path), wide(replacement), wide(&backup));
    // SAFETY: all buffers are NUL-terminated, live until return. Do not
    // ignore ACL or stream merge failures. Never retry with an unguarded rename.
    if unsafe {
        ReplaceFileW(
            old.as_ptr(),
            new.as_ptr(),
            prior.as_ptr(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        let error = io::Error::last_os_error();
        return Err(io::Error::new(
            error.kind(),
            format!(
                "replacement failed ({error}), inspect {} and {}",
                backup.display(),
                replacement.display()
            ),
        ));
    }
    Ok(backup)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn platform_exchange(_path: &Path, _replacement: &Path) -> io::Result<PathBuf> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "preserving replacement requires Windows or Linux",
    ))
}
