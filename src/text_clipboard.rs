use std::{mem, ptr, slice};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HWND},
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
    },
};

const CF_UNICODETEXT: u32 = 13;

struct Clipboard;

impl Clipboard {
    fn open(owner: HWND) -> Option<Self> {
        if unsafe { OpenClipboard(owner) } != 0 {
            Some(Self)
        } else {
            None
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}

pub fn read(owner: HWND) -> Option<String> {
    let _clipboard = Clipboard::open(owner)?;
    unsafe {
        let memory = GetClipboardData(CF_UNICODETEXT);
        if memory.is_null() {
            return None;
        }
        let size = GlobalSize(memory) / size_of::<u16>();
        let data = GlobalLock(memory).cast::<u16>();
        if data.is_null() {
            return None;
        }
        let units = slice::from_raw_parts(data, size);
        let result = units
            .iter()
            .position(|&u| u == 0)
            .map(|end| String::from_utf16_lossy(&units[..end]));
        GlobalUnlock(memory);
        result
    }
}

pub fn write(owner: HWND, units: &[u16]) -> bool {
    let Some(_clipboard) = Clipboard::open(owner) else {
        return false;
    };
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, mem::size_of_val(units) + size_of::<u16>());
        if memory.is_null() {
            return false;
        }
        let data = GlobalLock(memory).cast::<u16>();
        if !data.is_null() {
            ptr::copy_nonoverlapping(units.as_ptr(), data, units.len());
            *data.add(units.len()) = 0;
            GlobalUnlock(memory);
            if EmptyClipboard() != 0 && !SetClipboardData(CF_UNICODETEXT, memory).is_null() {
                return true; // Windows owns the allocation.
            }
        }
        GlobalFree(memory);
        false
    }
}
