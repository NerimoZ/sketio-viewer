//! Transactional NTFS can update the existing file object atomically, so all of
//! its hard links see the same version. An unsupported volume must reject the
//! save: substituting a renamed file would silently detach one of those links.
use std::{
    ffi::c_void,
    fs::File,
    io::{self, Seek, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    ptr,
};

use windows_sys::Win32::{
    Foundation::{FreeLibrary, GENERIC_READ, GENERIC_WRITE, HANDLE, HMODULE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileTransactedW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ,
        GetVolumeInformationByHandleW, OPEN_EXISTING,
    },
    System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
};

use super::{file_information, verify_original, wide};

type Create =
    unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, u32, *const u16) -> HANDLE;
type Finish = unsafe extern "system" fn(HANDLE) -> i32;

struct Ktm(HMODULE);
impl Drop for Ktm {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

pub(super) fn save_linked(
    original_handle: File,
    original_id: BY_HANDLE_FILE_INFORMATION,
    path: &Path,
    original: &[u8],
    bytes: &[u8],
) -> io::Result<()> {
    let mut fs_name = [0u16; 32];
    if unsafe {
        GetVolumeInformationByHandleW(
            original_handle.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if !fs_name.starts_with(&[b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0]) {
        return Err(io::Error::other(
            "An atomic update of hard links requires a transactional NTFS volume.",
        ));
    }
    // Load the transaction manager on demand. Ordinary documents do not need
    // KTM, including on Windows installations where it is unavailable.
    let module = unsafe {
        LoadLibraryExW(
            wide("ktmw32.dll").as_ptr(),
            ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(io::Error::last_os_error());
    }
    let module = Ktm(module);
    let load =
        |name| unsafe { GetProcAddress(module.0, name) }.ok_or_else(io::Error::last_os_error);
    // Signatures from ktmw32.h. Both optional pointer parameters are always NULL.
    let create: Create =
        unsafe { std::mem::transmute(load(c"CreateTransaction".as_ptr().cast())?) };
    let commit: Finish =
        unsafe { std::mem::transmute(load(c"CommitTransaction".as_ptr().cast())?) };
    let rollback: Finish =
        unsafe { std::mem::transmute(load(c"RollbackTransaction".as_ptr().cast())?) };
    // Limit how long a stalled transaction can retain the writer lock.
    let raw = unsafe {
        create(
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            0,
            0,
            30_000,
            ptr::null(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let transaction = unsafe { OwnedHandle::from_raw_handle(raw) };
    drop(original_handle);
    let result = (|| {
        let raw_file = unsafe {
            CreateFileTransactedW(
                wide(path).as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ,
                ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
                transaction.as_raw_handle(),
                ptr::null(),
                ptr::null(),
            )
        };
        if raw_file == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut file = unsafe { File::from_raw_handle(raw_file) };
        let current = file_information(&file)?;
        // Reopening inside the transaction leaves a short gap. Never write to
        // a different file that took the name, even if its contents are equal.
        if (
            current.dwVolumeSerialNumber,
            current.nFileIndexHigh,
            current.nFileIndexLow,
        ) != (
            original_id.dwVolumeSerialNumber,
            original_id.nFileIndexHigh,
            original_id.nFileIndexLow,
        ) {
            return Err(io::Error::other("A different file now occupies this path."));
        }
        verify_original(&mut file, original)?;
        file.rewind()?;
        file.write_all(bytes)?;
        file.set_len(bytes.len() as u64)?;
        file.sync_all()?;
        drop(file);
        if unsafe { commit(transaction.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if result.is_err() {
        unsafe { rollback(transaction.as_raw_handle()) };
    }
    result
}
