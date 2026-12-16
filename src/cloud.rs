//! Files that exist only in the cloud (OneDrive, iCloud, Dropbox…). Windows lists them like any other file, but
//! reading their contents downloads them, so Files asks here first and reads them only when the user wants that.

use std::fs::Metadata;
use std::path::Path;

/// The contents aren't on this PC: FILE_ATTRIBUTE_OFFLINE, RECALL_ON_OPEN or RECALL_ON_DATA_ACCESS.
pub fn attrs(a: u32) -> bool {
    a & (0x1000 | 0x4_0000 | 0x40_0000) != 0
}

/// Whether reading this file would download it.
pub fn only(md: &Metadata) -> bool {
    #[cfg(windows)]
    return !md.is_dir() && attrs(std::os::windows::fs::MetadataExt::file_attributes(md));
    #[cfg(not(windows))]
    {
        let _ = md;
        false
    }
}

/// Same, for a path. Looking at the attributes doesn't download anything.
pub fn path(p: &Path) -> bool {
    std::fs::metadata(crate::forcedel::verbatim(p)).is_ok_and(|m| only(&m))
}

/// Marks a normal file the way a cloud-only file is marked, for tests.
#[cfg(all(test, windows))]
pub fn mark(p: &Path, on: bool) {
    let w: Vec<u16> = p.to_string_lossy().encode_utf16().chain([0]).collect();
    let a = if on { 0x1000 | 0x20 } else { 0x20 };
    assert!(unsafe { windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(w.as_ptr(), a) } != 0);
    assert_eq!(path(p), on);
}
