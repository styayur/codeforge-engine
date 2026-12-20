//! A successful replacement must account for the file it displaced. The
//! editor lock serializes our own callers. A competing rename does not honor
//! that lock, so inspect the displaced object too, without reopening the old
//! pathname to infer which object was there.
use super::{TransactionManager, TransformError, hash_text};
use codeforge_workspace::artifact::{exchange, reject_links};
use std::{fs, io, path::Path};

impl TransactionManager {
    pub(super) fn install(
        &self,
        staged: tempfile::NamedTempFile,
        path: &Path,
        expected: &str,
        content: &str,
    ) -> Result<(), TransformError> {
        // Disarm tempfile cleanup before making this name refer to user data.
        #[cfg(windows)]
        let security = (
            file_id(staged.as_file())?,
            super::file_security(staged.path())?,
        );
        let (file, temporary) = staged.keep().map_err(|e| e.error)?;
        drop(file);
        #[cfg(test)]
        if std::env::var_os("ERGONDESU_TEST_FINAL_RACE").as_deref() == Some(path.as_os_str()) {
            let outsider = path.with_extension("outsider");
            let status = std::process::Command::new(std::env::current_exe()?)
                .args(["--exact", "tests::external_writer_at_exchange_is_preserved"])
                .env("ERGONDESU_TEST_RACER", &outsider)
                .status()?;
            assert!(status.success());
        }
        let displaced = exchange(&self.workspace_root, path, &temporary)?;
        super::sync_parent(path)?;
        if self.matches_file(&displaced, expected) {
            #[cfg(windows)]
            preserve_acl(path, security.0, &security.1)?;
            fs::remove_file(displaced)?;
            return Ok(());
        }
        // A non-cooperating writer won. Keep its bytes. If our replacement
        // is still visible restore the displaced object. The reverse exchange
        // itself preserves the displaced name if another writer races it.
        reject_links(&self.workspace_root, &displaced)?;
        if displaced.is_file() && self.matches_file(path, &hash_text(content)) {
            let second = exchange(&self.workspace_root, path, &displaced)?;
            if self.matches_file(&second, &hash_text(content)) {
                fs::remove_file(second)?;
            } else {
                return Err(io::Error::other(format!(
                    "concurrent edits retained at {} and {}",
                    path.display(),
                    second.display()
                ))
                .into());
            }
        } else {
            return Err(io::Error::other(format!(
                "concurrent edits retained at {} and {}",
                path.display(),
                displaced.display()
            ))
            .into());
        }
        super::sync_parent(path)?;
        Err(TransformError::StalePreview(path.to_path_buf()))
    }
}

#[cfg(windows)]
fn file_id(file: &fs::File) -> io::Result<[u64; 3]> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            file: *mut std::ffi::c_void,
            class: i32,
            info: *mut u64,
            size: u32,
        ) -> i32;
    }
    // FileIdInfo: volume serial followed by a 128-bit file id.
    let mut id = [0u64; 3];
    // SAFETY: the file handle remains open and the buffer is exactly 24 bytes.
    if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), 18, id.as_mut_ptr(), 24) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(id)
}

// ReplaceFile can recalculate inheritance bits even on an otherwise identical
// ACL. Only restore the original DACL to our own staged file, holding a handle
// which denies further replacement. Compare the complete descriptor afterwards.
#[cfg(windows)]
fn preserve_acl(path: &Path, id: [u64; 3], descriptor: &[u8]) -> io::Result<()> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn SetKernelObjectSecurity(
            handle: *mut std::ffi::c_void,
            fields: u32,
            security: *const u8,
        ) -> i32;
    }
    if super::file_security(path)? == descriptor {
        return Ok(());
    }
    // READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES. FILE_SHARE_READ.
    let file = fs::OpenOptions::new()
        .read(true)
        .access_mode(0x60080)
        .share_mode(1)
        .open(path)?;
    if file_id(&file)? != id {
        return Err(io::Error::other("replacement identity changed"));
    }
    // SAFETY: the self-relative descriptor was obtained from GetFileSecurityW
    // on the original. The handle pins the checked replacement across the call.
    if unsafe { SetKernelObjectSecurity(file.as_raw_handle(), 4, descriptor.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if super::file_security(path)? != descriptor {
        return Err(io::Error::other("replacement ACL mismatch"));
    }
    Ok(())
}
