use std::{
    ffi::OsStr,
    mem::{self, MaybeUninit},
    os::windows::ffi::OsStrExt,
    ptr, slice,
};

use crate::{live_markdown::Style, live_rtf, native_paint::Palette};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
    Graphics::Gdi::InvalidateRect,
    System::LibraryLoader::LoadLibraryW,
    UI::{
        Controls::{NMHDR, ShowScrollBar},
        WindowsAndMessaging::{
            ES_AUTOVSCROLL, ES_MULTILINE, ES_NOHIDESEL, ES_READONLY, GWL_STYLE, GetWindowLongW,
            IsWindowVisible, SB_HORZ, SendMessageW, WM_LBUTTONUP, WM_SETREDRAW, WM_SETTEXT,
            WM_USER,
        },
    },
};
use windows_sys::core::GUID;

pub const CLASS: &str = "RICHEDIT50W";
pub const STYLE: u32 = (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY | ES_NOHIDESEL) as u32;

// RichEdit messages and structures follow the packing and definitions in the Windows SDK's Richedit.h.
const EM_EXGETSEL: u32 = WM_USER + 52;
const EM_GETTEXTRANGE: u32 = WM_USER + 75;
const EM_SETTARGETDEVICE: u32 = WM_USER + 72;
const ENM_SELCHANGE: LPARAM = 0x0008_0000;
const EN_SELCHANGE: u32 = 0x0702;
const EM_EXSETSEL: u32 = WM_USER + 55;
const EM_SETBKGNDCOLOR: u32 = WM_USER + 67;
const EM_SETCHARFORMAT: u32 = WM_USER + 68;
const EM_SETEVENTMASK: u32 = WM_USER + 69;
const EM_STREAMIN: u32 = WM_USER + 73;
const EM_GETSCROLLPOS: u32 = WM_USER + 221;
const EM_SETSCROLLPOS: u32 = WM_USER + 222;
const EM_GETZOOM: u32 = WM_USER + 224;
const EM_SETZOOM: u32 = WM_USER + 225;
const EM_GETTEXTLENGTHEX: u32 = WM_USER + 95;
const EM_POSFROMCHAR: u32 = 0x00d6;
const EM_CHARFROMPOS: u32 = 0x00d7;
const EM_SETRECTNP: u32 = 0x00b4;
const EM_SCROLLCARET: u32 = 0x00b7;
const SF_RTF: WPARAM = 0x0002;
const SF_TEXT_UTF8: WPARAM = (65001 << 16) | 0x0020 | 0x0001; // CP_UTF8 | SF_USECODEPAGE | SF_TEXT
const STREAM_TEXT_THRESHOLD: usize = 256 * 1024;
const SFF_SELECTION: WPARAM = 0x8000;
const ENM_LINK: LPARAM = 0x0400_0000;
const EN_LINK: u32 = 0x070b;
const SCF_SELECTION: WPARAM = 1;
const CFM_LINK: u32 = 0x20;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(C)]
pub struct CharRange {
    pub start: i32,
    pub end: i32,
}

#[repr(C, packed(4))]
struct EditStream {
    cookie: usize,
    error: u32,
    callback: unsafe extern "system" fn(usize, *mut u8, i32, *mut i32) -> u32,
}

#[repr(C, packed(4))]
struct LinkNotification {
    header: NMHDR,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    range: CharRange,
}

#[repr(C)]
struct CharFormat {
    size: u32,
    mask: u32,
    effects: u32,
    height: i32,
    offset: i32,
    text_color: u32,
    charset: u8,
    pitch_family: u8,
    face: [u16; 32],
}

pub fn has_history(control: HWND) -> bool {
    unsafe {
        SendMessageW(control, 0x00c6, 0, 0) != 0 // EM_CANUNDO
            || SendMessageW(control, WM_USER + 85, 0, 0) != 0 // EM_CANREDO
    }
}

pub fn read_only(control: HWND, locked: bool) {
    unsafe { SendMessageW(control, 0x00cf, usize::from(locked), 0) }; // EM_SETREADONLY
}

pub fn is_read_only(control: HWND) -> bool {
    unsafe { GetWindowLongW(control, GWL_STYLE) & ES_READONLY != 0 }
}

pub fn set_palette(control: HWND, palette: Palette) {
    unsafe { SendMessageW(control, EM_SETBKGNDCOLOR, 0, palette.paper as LPARAM) };
    format(control, Style::default(), palette, 0);
}

pub fn new_text(control: HWND, source: &str, palette: Palette, limit: u64) {
    unsafe {
        SendMessageW(control, EM_SETEVENTMASK, 0, 0);
        SendMessageW(control, WM_SETTEXT, 0, wide("").as_ptr() as LPARAM);
        set_palette(control, palette);
        SendMessageW(control, WM_USER + 53, 0, limit as LPARAM);
    }
    // Keep the Windows-measured faster RTF path first. SF_TEXT callback
    // preparation is cheaper in Rust, but its native loading/layout was
    // substantially slower end to end on normal large documents.
    let editable = !is_read_only(control);
    let streamed = (source.len() >= STREAM_TEXT_THRESHOLD
        || (editable && source.contains('\u{2029}')))
        && (stream_plain_rtf(control, source, palette)
            || (!source.starts_with('\u{feff}')
                && !crate::editor_text::needs_encoding(source)
                && stream_in(control, source, SF_TEXT_UTF8).is_ok()));
    if !streamed {
        let source = crate::file_edit::normalized(source);
        let mut units = wide(&*source);
        if editable {
            for unit in &mut units {
                *unit = crate::editor_text::plain_fallback(*unit);
            }
        }
        unsafe { SendMessageW(control, WM_SETTEXT, 0, units.as_ptr() as LPARAM) };
    }
    unsafe {
        SendMessageW(control, 0x00cd, 0, 0); // EM_EMPTYUNDOBUFFER
        SendMessageW(control, EM_SETEVENTMASK, 0, ENM_SELCHANGE | 1); // ENM_CHANGE
    }
}

/// Installs a fresh editable document without streaming the same text in as plain text first.
pub fn new_styled_text(control: HWND, rtf: &str, palette: Palette) -> std::io::Result<()> {
    unsafe {
        SendMessageW(control, EM_SETEVENTMASK, 0, 0);
        SendMessageW(control, EM_SETBKGNDCOLOR, 0, palette.paper as LPARAM);
        SendMessageW(
            control,
            WM_USER + 53,
            0,
            crate::document::MARKDOWN_DOCUMENT_LIMIT as LPARAM,
        );
    }
    let result = stream_in(control, rtf, SF_RTF);
    unsafe {
        SendMessageW(control, 0x00cd, 0, 0); // EM_EMPTYUNDOBUFFER
        SendMessageW(control, EM_SETEVENTMASK, 0, ENM_SELCHANGE | 1); // ENM_CHANGE
    }
    result
}

pub fn source(control: HWND) -> String {
    get_text(control, 0)
}

pub fn search_text(control: HWND) -> String {
    String::from_utf16_lossy(&search_units(control))
}

pub fn search_units(control: HWND) -> Vec<u16> {
    // Preserve native character offsets across table delimiters and embedded objects.
    const GT_RAWTEXT: u32 = 4;
    let mut text = get_text_units(control, GT_RAWTEXT);
    if is_read_only(control) {
        normalize_search_units(&mut text);
    } else {
        normalize_source_units(&mut text);
    }
    text
}

fn normalize_search_units(text: &mut [u16]) {
    let mut units = text.iter_mut().peekable();
    while let Some(unit) = units.next() {
        *unit = match *unit {
            0x000d => 0x000a,
            0xfff9 | 0xfffb | 0x0007 => 0x0009,
            0xd800..=0xdbff
                if units
                    .peek()
                    .is_some_and(|next| matches!(**next, 0xdc00..=0xdfff)) =>
            {
                units.next();
                *unit
            }
            0xd800..=0xdfff => 0xfffd,
            value => value,
        };
    }
}

fn get_text(control: HWND, flags: u32) -> String {
    let mut text = get_text_units(control, flags);
    source_from_units(&mut text, is_read_only(control))
}

fn source_from_units(text: &mut [u16], read_only: bool) -> String {
    #[cfg(target_arch = "x86_64")]
    if let Some(ascii) = fast_ascii_source(text, read_only) {
        return ascii;
    }
    if read_only {
        normalize_newlines(text);
    } else {
        normalize_source_units(text);
    }
    if text.iter().all(|&unit| unit < 128) {
        let bytes = text.iter().map(|&unit| unit as u8).collect();
        // Every element above was checked to be ASCII.
        unsafe { String::from_utf8_unchecked(bytes) }
    } else {
        String::from_utf16_lossy(text)
    }
}

/// Convert the ordinary large ASCII case without modifying or rescanning the
/// UTF-16 snapshot. Keep a substantial ASCII prefix when Unicode appears
/// late, so a single unusual character does not force a second full pass.
#[cfg(target_arch = "x86_64")]
fn fast_ascii_source(text: &mut [u16], read_only: bool) -> Option<String> {
    use std::arch::x86_64::*;

    let eligible = |&unit: &u16| unit < 128 && (read_only || !matches!(unit, 8 | 10));
    // Unicode often appears early. Don't reserve a document-sized ASCII
    // output for such input; small strings are already cheap to normalize.
    if text.len() < 128 || !text[..64].iter().all(eligible) {
        return None;
    }
    let (chunks, tail) = text.as_chunks::<16>();
    let mut bytes = Vec::<u8>::with_capacity(text.len().saturating_add(16));
    let mut prefix = 0;
    // SAFETY: SSE2 is a baseline x86_64 feature. Each unaligned pointer
    // reads 8 u16 units from a full 16-unit chunk. The written bytes fit
    // in the reserved capacity; length is set only after every block succeeds.
    unsafe {
        let outside_ascii = _mm_set1_epi16(!127);
        let zero = _mm_setzero_si128();
        let cr = _mm_set1_epi16(13);
        let difference = _mm_set1_epi16(3);
        let projection_8 = _mm_set1_epi16(8);
        let projection_10 = _mm_set1_epi16(10);
        let project = |units| {
            if read_only {
                zero
            } else {
                _mm_or_si128(
                    _mm_cmpeq_epi16(units, projection_8),
                    _mm_cmpeq_epi16(units, projection_10),
                )
            }
        };
        let normalize =
            |units| _mm_sub_epi16(units, _mm_and_si128(_mm_cmpeq_epi16(units, cr), difference));
        let dest = bytes.as_mut_ptr();
        for chunk in chunks {
            let at = chunk.as_ptr();
            let a = _mm_loadu_si128(at.cast());
            let b = _mm_loadu_si128(at.add(8).cast());
            let wide = _mm_and_si128(_mm_or_si128(a, b), outside_ascii);
            let invalid = _mm_or_si128(wide, _mm_or_si128(project(a), project(b)));
            if _mm_movemask_epi8(_mm_cmpeq_epi16(invalid, zero)) != 0xffff {
                break;
            }
            _mm_storeu_si128(
                dest.add(prefix).cast(),
                _mm_packus_epi16(normalize(a), normalize(b)),
            );
            prefix += 16;
        }
        bytes.set_len(prefix);
    }
    if prefix == chunks.len() * 16 {
        let eligible_tail = tail.iter().take_while(|unit| eligible(unit));
        bytes.extend(eligible_tail.map(|&unit| if unit == 13 { 10 } else { unit as u8 }));
        prefix = bytes.len();
    }
    // Avoid allocating both strings or decode state for documents whose first
    // Unicode character is relatively early; let the existing route handle it.
    if prefix != text.len() && prefix < text.len() - text.len() / 4 {
        return None;
    }
    // SAFETY: all bytes that were retained came from an ASCII-validated
    // block/tail; CR normalization cannot write a non-ASCII byte.
    let mut output = unsafe { String::from_utf8_unchecked(bytes) };
    let suffix = &mut text[prefix..];
    if !suffix.is_empty() {
        // The validated prefix contains no surrogate; this split cannot
        // change which high/low pairs or projection symbols decode together.
        if read_only {
            normalize_newlines(suffix);
        } else {
            normalize_source_units(suffix);
        }
        output.extend(
            char::decode_utf16(suffix.iter().copied())
                .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER)),
        );
    }
    Some(output)
}

fn normalize_source_units(text: &mut [u16]) {
    crate::editor_text::decode(text);
    normalize_newlines(text);
}

fn normalize_newlines(text: &mut [u16]) {
    for unit in text {
        if *unit == 13 {
            *unit = 10;
        }
    }
}

fn get_text_units(control: HWND, flags: u32) -> Vec<u16> {
    #[repr(C, packed(4))]
    struct GetText {
        bytes: u32,
        flags: u32,
        code_page: u32,
        default_char: usize,
        used_default_char: usize,
    }
    let length = if flags & 2 != 0 {
        let selected = selection(control);
        (selected.end - selected.start).max(0) as usize
    } else {
        text_length(control)
    };
    let mut text = vec![0u16; length + 1];
    let request = GetText {
        bytes: (text.len() * size_of::<u16>()) as u32,
        flags,
        code_page: 1200,
        default_char: 0,
        used_default_char: 0,
    };
    let used = unsafe {
        SendMessageW(
            control,
            WM_USER + 94,
            ptr::from_ref(&request) as WPARAM,
            text.as_mut_ptr() as LPARAM,
        )
    }
    .max(0) as usize;
    text.truncate(used);
    text
}

pub fn set_paragraph(
    control: HWND,
    at: CharRange,
    indent: i32,
    min_height: i32,
    space_after: i32,
    collapsed: bool,
) {
    #[repr(C)]
    struct ParaFormat2 {
        size: u32,
        mask: u32,
        numbering: u16,
        effects: u16,
        indent: i32,
        right: i32,
        offset: i32,
        alignment: u16,
        tab_count: i16,
        tabs: [i32; 32],
        space_before: i32,
        space_after: i32,
        line_spacing: i32,
        style: i16,
        spacing_rule: u8,
        outline: u8,
        extended: [u16; 8],
    }
    let format = ParaFormat2 {
        size: size_of::<ParaFormat2>() as u32,
        mask: 0x0001 | 0x0080 | 0x0100, // PFM_STARTINDENT | PFM_SPACEAFTER | PFM_LINESPACING
        space_after,
        indent,
        line_spacing: if collapsed { 15 } else { min_height },
        spacing_rule: if collapsed {
            4
        } else if min_height > 0 {
            3
        } else {
            0
        },
        ..unsafe { mem::zeroed() }
    };
    select(control, at, false);
    unsafe { SendMessageW(control, WM_USER + 71, 0, ptr::from_ref(&format) as LPARAM) }; // EM_SETPARAFORMAT
}

pub fn set_style(control: HWND, range: CharRange, style: Style, palette: Palette) {
    select(control, range, false);
    format(control, style, palette, SCF_SELECTION);
}

fn format(control: HWND, style: Style, palette: Palette, scope: WPARAM) {
    const BOLD: u32 = 1;
    const ITALIC: u32 = 2;
    const UNDERLINE: u32 = 4;
    const STRIKE: u32 = 8;
    const HIDDEN: u32 = 0x100;
    const SIZE: u32 = 0x8000_0000;
    const COLOR: u32 = 0x4000_0000;
    const FACE: u32 = 0x2000_0000;
    #[repr(C)]
    struct Format2 {
        size: u32,
        mask: u32,
        effects: u32,
        height: i32,
        offset: i32,
        text_color: u32,
        charset: u8,
        pitch_family: u8,
        face: [u16; 32],
        weight: u16,
        extended: [u32; 6],
    }
    let (height, face, bold, italic) = crate::text_tools::with_font(|font| {
        let height = if style.size == 0 {
            font.height
        } else {
            style.size * font.height / 220
        };
        let mut face = [0; 32];
        let family = if style.code { "Consolas" } else { &font.face };
        for (slot, unit) in face.iter_mut().zip(family.encode_utf16()) {
            *slot = unit;
        }
        (
            height,
            face,
            style.bold || font.bold,
            style.italic || font.italic,
        )
    });
    let appearance = Format2 {
        size: mem::size_of::<Format2>() as u32,
        mask: SIZE | COLOR | FACE | BOLD | ITALIC | UNDERLINE | STRIKE | HIDDEN,
        effects: (u32::from(bold) * BOLD)
            | (u32::from(italic) * ITALIC)
            | (u32::from(style.accent) * UNDERLINE)
            | (u32::from(style.strike) * STRIKE)
            | (u32::from(style.hidden) * HIDDEN),
        height,
        text_color: if style.accent || style.code {
            palette.accent
        } else {
            palette.ink
        },
        offset: 0,
        charset: 1,
        pitch_family: 0,
        face,
        weight: 0,
        extended: [0; 6],
    };
    unsafe {
        SendMessageW(
            control,
            EM_SETCHARFORMAT,
            scope,
            ptr::from_ref(&appearance) as LPARAM,
        )
    };
}

pub fn replace(control: HWND, range: CharRange, text: &[u16]) {
    if let Err(message) = try_replace(control, range, text) {
        crate::alert(control, message);
    }
}

fn try_replace(control: HWND, range: CharRange, text: &[u16]) -> Result<(), &'static str> {
    let previous = selection(control);
    select(control, range, false);
    let range = selection(control); // Resolve -1 and clamp to the current document.
    let selected = range.end.saturating_sub(range.start) as usize;
    let unchanged = text_length(control).saturating_sub(selected);
    let mut inserted = text.strip_suffix(&[0]).unwrap_or(text).len();
    inserted -= text.windows(2).filter(|pair| *pair == [13, 10]).count();
    let expected = unchanged.saturating_add(inserted);
    let limit = unsafe { SendMessageW(control, 0x00d5, 0, 0) } as usize; // EM_GETLIMITTEXT
    if expected > limit {
        select(control, previous, false);
        return Err("The replacement exceeds the document size limit.");
    }
    if text.contains(&0x2029) {
        let rtf = live_rtf::selection_rtf(text);
        if stream_in(control, &rtf, SF_RTF | SFF_SELECTION).is_ok()
            && text_length(control) == expected
        {
            return Ok(());
        }
        // A failed import may have replaced only part of the selection. The text
        // on either side is untouched, so replace precisely what it left behind.
        let current_end = range.start + text_length(control).saturating_sub(unchanged) as i32;
        select(
            control,
            CharRange {
                start: range.start,
                end: current_end,
            },
            false,
        );
        let fallback: Vec<_> = text
            .iter()
            .copied()
            .map(crate::editor_text::plain_fallback)
            .collect();
        unsafe { SendMessageW(control, 0x00c2, 1, fallback.as_ptr() as LPARAM) };
    } else {
        let text = crate::editor_text::encode_units(text);
        unsafe { SendMessageW(control, 0x00c2, 1, text.as_ptr() as LPARAM) };
    }
    (text_length(control) == expected)
        .then_some(())
        .ok_or("Windows could not complete the text replacement.")
}

pub fn plain_paste(control: HWND) {
    if let Some(text) = crate::text_clipboard::read(control)
        && !text.is_empty()
    {
        replace(control, selection(control), &wide(text));
    }
}

/// Let RichEdit provide its usual rich clipboard formats for ordinary selections.
/// Escaped text must leave the app as valid, original Unicode.
pub fn copy_special_text(control: HWND, cut: bool) -> bool {
    if is_read_only(control) {
        return false;
    }
    let mut units = get_text_units(control, 2); // GT_SELECTION
    let has_control_break = units.iter().any(|u| matches!(u, 11 | 12));
    if !crate::editor_text::decode(&mut units) && !has_control_break {
        return false;
    }
    let text = String::from_utf16_lossy(&units).replace('\r', "\r\n");
    if crate::text_clipboard::write(control, &text.encode_utf16().collect::<Vec<_>>()) && cut {
        replace(control, selection(control), &[0]);
    }
    true
}

type Interface = *mut *const usize;

struct TomInterface(Interface);

impl Drop for TomInterface {
    fn drop(&mut self) {
        unsafe {
            let release: unsafe extern "system" fn(Interface) -> u32 =
                mem::transmute(*(*self.0).add(2));
            release(self.0);
        }
    }
}

fn text_document(control: HWND) -> Option<TomInterface> {
    // ITextDocument comes from RichEdit's IRichEditOle via QueryInterface.
    type Query = unsafe extern "system" fn(Interface, *const GUID, *mut Interface) -> i32;
    const TEXT_DOCUMENT: GUID = GUID::from_u128(0x8cc497c0_a1df_11ce_8098_00aa0047be5d);
    let mut ole: Interface = ptr::null_mut();
    unsafe {
        SendMessageW(control, WM_USER + 60, 0, ptr::from_mut(&mut ole) as LPARAM);
        if ole.is_null() {
            return None;
        }
        let ole = TomInterface(ole);
        let mut document: Interface = ptr::null_mut();
        let query: Query = mem::transmute(**ole.0);
        let result = query(ole.0, &TEXT_DOCUMENT, &mut document);
        (result >= 0 && !document.is_null()).then(|| TomInterface(document))
    }
}

pub fn format_without_undo(control: HWND, apply: impl FnOnce()) {
    type Undo = unsafe extern "system" fn(Interface, i32, *mut i32) -> i32;
    type Freeze = unsafe extern "system" fn(Interface, *mut i32) -> i32;
    const TOM_SUSPEND: i32 = -9999995;
    const TOM_RESUME: i32 = -9999994;
    let Some(document) = text_document(control) else {
        return;
    };
    unsafe {
        let undo: Undo = mem::transmute(*(*document.0).add(22));
        if undo(document.0, TOM_SUSPEND, ptr::null_mut()) >= 0 {
            let freeze: Freeze = mem::transmute(*(*document.0).add(18));
            let unfreeze: Freeze = mem::transmute(*(*document.0).add(19));
            let mut count = 0;
            let frozen = freeze(document.0, &mut count) >= 0;
            apply();
            if frozen {
                unfreeze(document.0, &mut count);
            }
            undo(document.0, TOM_RESUME, ptr::null_mut());
        }
    }
}

pub fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain([0]).collect()
}

pub fn load_control() -> std::io::Result<()> {
    let library = unsafe { LoadLibraryW(wide("msftedit.dll").as_ptr()) };
    if library.is_null() {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn set_wrap(control: HWND, wrap: bool) {
    unsafe {
        SendMessageW(control, EM_SETTARGETDEVICE, 0, LPARAM::from(!wrap));
        ShowScrollBar(control, SB_HORZ, i32::from(!wrap));
    }
}

pub unsafe fn selection_changed(data: LPARAM, control: HWND) -> bool {
    if data == 0 {
        return false;
    }
    let header = unsafe { &*(data as *const NMHDR) };
    header.hwndFrom == control && header.code == EN_SELCHANGE
}

#[derive(Clone, Copy)]
pub struct Cursor {
    pub line: i32,
    pub column: usize,
    pub selected: usize,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            line: 1,
            column: 1,
            selected: 0,
        }
    }
}

pub fn cursor(control: HWND, selection: CharRange) -> Cursor {
    let caret = selection.end.max(0);
    let (line, start) = paragraph_at(control, caret).unwrap_or_else(|| {
        let mut line = 1;
        let mut start = 0;
        for (index, unit) in search_units(control)
            .into_iter()
            .take(caret as usize)
            .enumerate()
        {
            if unit == u16::from(b'\n') {
                line += 1;
                start = index as i32 + 1;
            }
        }
        (line, start)
    });
    Cursor {
        line,
        column: unicode_count(control, CharRange { start, end: caret }) + 1,
        selected: unicode_count(control, selection),
    }
}

fn paragraph_at(control: HWND, caret: i32) -> Option<(i32, i32)> {
    // The TOM paragraph index ignores display wrapping. Use a detached range
    // so measuring the position never changes the user's selection or scroll.
    const TOM_PARAGRAPH: i32 = 4;
    type Range = unsafe extern "system" fn(Interface, i32, i32, *mut Interface) -> i32;
    type GetIndex = unsafe extern "system" fn(Interface, i32, *mut i32) -> i32;
    type StartOf = unsafe extern "system" fn(Interface, i32, i32, *mut i32) -> i32;
    let document = text_document(control)?;
    unsafe {
        let make_range: Range = mem::transmute(*(*document.0).add(24));
        let mut range = ptr::null_mut();
        if make_range(document.0, caret, caret, &mut range) < 0 || range.is_null() {
            return None;
        }
        let range = TomInterface(range);
        let get_index: GetIndex = mem::transmute(*(*range.0).add(26));
        let start_of: StartOf = mem::transmute(*(*range.0).add(33));
        let mut line = 0;
        let mut delta = 0;
        if get_index(range.0, TOM_PARAGRAPH, &mut line) < 0
            || line < 1
            || start_of(range.0, TOM_PARAGRAPH, 0, &mut delta) < 0
        {
            return None;
        }
        Some((line, caret + delta))
    }
}

fn unicode_count(control: HWND, range: CharRange) -> usize {
    let len = range.end.saturating_sub(range.start).max(0) as usize;
    if len == 0 {
        return 0;
    }
    #[repr(C)]
    struct TextRange {
        range: CharRange,
        text: *mut u16,
    }
    let mut text = vec![0u16; len + 1];
    let mut request = TextRange {
        range,
        text: text.as_mut_ptr(),
    };
    let copied = unsafe {
        SendMessageW(
            control,
            EM_GETTEXTRANGE,
            0,
            ptr::from_mut(&mut request) as LPARAM,
        )
    };
    if copied < 0 {
        return len;
    }
    char::decode_utf16(text[..len.min(copied as usize)].iter().copied()).count()
}

pub fn zoom(control: HWND, percent: u32) -> bool {
    // EM_SETZOOM can force the control to reflow the complete document, even
    // though a fresh control already has the requested default scale.
    let mut numerator = 0u32;
    let mut denominator = 0u32;
    unsafe {
        if SendMessageW(
            control,
            EM_GETZOOM,
            ptr::from_mut(&mut numerator) as WPARAM,
            ptr::from_mut(&mut denominator) as LPARAM,
        ) != 0
            && ((numerator == 0 && denominator == 0 && percent == 100)
                || (denominator != 0
                    && u64::from(numerator) * 100 == u64::from(denominator) * u64::from(percent)))
        {
            return true;
        }
        SendMessageW(control, EM_SETZOOM, percent as WPARAM, 100) != 0
    }
}

pub fn char_at(control: HWND, point: POINT) -> Option<i32> {
    let index =
        unsafe { SendMessageW(control, EM_CHARFROMPOS, 0, ptr::from_ref(&point) as LPARAM) } as i32;
    (index >= 0).then_some(index)
}

pub fn char_position(control: HWND, index: i32) -> Option<POINT> {
    let mut point = POINT { x: 0, y: i32::MIN };
    unsafe {
        SendMessageW(
            control,
            EM_POSFROMCHAR,
            ptr::from_mut(&mut point) as WPARAM,
            index as LPARAM,
        )
    };
    (point.y != i32::MIN).then_some(point)
}

pub fn position(control: HWND) -> POINT {
    let mut point = POINT { x: 0, y: 0 };
    unsafe {
        SendMessageW(
            control,
            EM_GETSCROLLPOS,
            0,
            ptr::from_mut(&mut point) as LPARAM,
        )
    };
    point
}

pub fn text_length(control: HWND) -> usize {
    #[repr(C)]
    struct LengthOptions {
        flags: u32,
        code_page: u32,
    }
    const GTL_PRECISE_NUMCHARS: u32 = 0x0002 | 0x0008;
    let options = LengthOptions {
        flags: GTL_PRECISE_NUMCHARS,
        code_page: 1200,
    };
    let length = unsafe {
        SendMessageW(
            control,
            EM_GETTEXTLENGTHEX,
            ptr::from_ref(&options) as WPARAM,
            0,
        )
    };
    length.max(0) as usize
}

pub fn last_line_y(control: HWND) -> Option<i32> {
    let length = text_length(control);
    char_position(control, length.checked_sub(1)? as i32).map(|point| point.y)
}

pub fn set_position(control: HWND, point: POINT) {
    unsafe { SendMessageW(control, EM_SETSCROLLPOS, 0, ptr::from_ref(&point) as LPARAM) };
}

pub fn size(control: HWND, width: i32, height: i32, pad: i32) {
    let rect = RECT {
        left: pad,
        top: 4,
        right: (width - pad).max(pad + 1),
        bottom: height.max(5),
    };
    unsafe { SendMessageW(control, EM_SETRECTNP, 0, ptr::from_ref(&rect) as LPARAM) };
}

pub fn select(control: HWND, range: CharRange, scroll: bool) {
    unsafe {
        SendMessageW(control, EM_EXSETSEL, 0, ptr::from_ref(&range) as LPARAM);
        if scroll {
            SendMessageW(control, EM_SCROLLCARET, 0, 0);
        }
    }
}

pub fn selection(control: HWND) -> CharRange {
    let mut range = CharRange::default();
    unsafe { SendMessageW(control, EM_EXGETSEL, 0, ptr::from_mut(&mut range) as LPARAM) };
    range
}

pub unsafe fn clicked_link(data: LPARAM, control: HWND) -> Option<CharRange> {
    if data == 0 {
        return None;
    }
    // SAFETY: WM_NOTIFY passes a valid NMHDR for this synchronous message.
    let header = unsafe { &*(data as *const NMHDR) };
    if header.hwndFrom != control || header.code != EN_LINK {
        return None;
    }
    let event = unsafe { ptr::read_unaligned(data as *const LinkNotification) };
    (event.message == WM_LBUTTONUP).then_some(event.range)
}

pub fn show(
    control: HWND,
    rtf: &str,
    background: u32,
    links: impl IntoIterator<Item = CharRange>,
) -> std::io::Result<()> {
    let repaint = unsafe { IsWindowVisible(control) != 0 };
    let resume_drawing = || {
        if repaint {
            unsafe {
                SendMessageW(control, WM_SETREDRAW, 1, 0);
                InvalidateRect(control, ptr::null(), 0);
            }
        }
    };
    unsafe {
        if repaint {
            SendMessageW(control, WM_SETREDRAW, 0, 0);
        }
        SendMessageW(control, EM_SETEVENTMASK, 0, 0);
        // Clear editor-mode formatting before importing a new native layout.
        SendMessageW(control, WM_SETTEXT, 0, wide("").as_ptr() as LPARAM);
        SendMessageW(control, EM_SETBKGNDCOLOR, 0, background as LPARAM);
    }
    // RichEdit silently drops inline pictures when it imports into a read-only control.
    let locked = is_read_only(control);
    if locked {
        read_only(control, false);
    }
    let result = stream_in(control, rtf, SF_RTF);
    if locked {
        read_only(control, true);
    }
    if let Err(error) = result {
        resume_drawing();
        return Err(error);
    }
    let format = CharFormat {
        size: mem::size_of::<CharFormat>() as u32,
        mask: CFM_LINK,
        effects: CFM_LINK,
        height: 0,
        offset: 0,
        text_color: 0,
        charset: 0,
        pitch_family: 0,
        face: [0; 32],
    };
    unsafe { SendMessageW(control, EM_SETEVENTMASK, 0, ENM_LINK | ENM_SELCHANGE) };
    for range in links {
        select(control, range, false);
        unsafe {
            SendMessageW(
                control,
                EM_SETCHARFORMAT,
                SCF_SELECTION,
                ptr::from_ref(&format) as LPARAM,
            )
        };
    }
    select(control, CharRange::default(), true);
    resume_drawing();
    Ok(())
}

/// Imports identical text with new formatting while keeping the native edit history.
/// The caller restores the caret and scroll position after the import.
pub fn restyle_rtf(control: HWND, rtf: &str) -> std::io::Result<()> {
    let mut result = Err(std::io::Error::other("RichEdit could not suspend undo"));
    format_without_undo(control, || {
        let mask = unsafe { SendMessageW(control, EM_SETEVENTMASK, 0, 0) };
        select(control, CharRange { start: 0, end: -1 }, false);
        result = stream_in(control, rtf, SF_RTF | SFF_SELECTION);
        unsafe { SendMessageW(control, EM_SETEVENTMASK, 0, mask) };
    });
    result
}

fn stream_in(control: HWND, source: &str, flags: WPARAM) -> std::io::Result<()> {
    let mut input = StreamInput {
        remaining: source,
        normalize_newlines: flags == SF_TEXT_UTF8,
    };
    stream_from(control, flags, &mut |buffer| input.read(buffer))?;
    if !input.remaining.is_empty() {
        return Err(std::io::Error::other(
            "RichEdit did not read the full text stream",
        ));
    }
    Ok(())
}

#[cfg(test)]
fn can_stream_plain(source: &str) -> bool {
    if source.starts_with('\u{feff}') {
        return false;
    }
    let bytes = source.as_bytes();
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::*;
        let prefix_limit = bytes.len().saturating_sub(2);
        let (chunks, _) = bytes[..prefix_limit].as_chunks::<16>();
        for (index, chunk) in chunks.iter().enumerate() {
            // SAFETY: SSE2 is a baseline x86_64 feature. The unaligned reads
            // of 16 bytes at offset+1 and offset+2 fit in the two excluded
            // suffix bytes even for the block at the very end.
            let (controls, leads) = unsafe {
                let w = _mm_loadu_si128(chunk.as_ptr().cast());
                let byte = |v| _mm_set1_epi8(v as i8);
                let eq = |v| _mm_cmpeq_epi8(w, byte(v));
                let c0 = _mm_cmpeq_epi8(_mm_and_si128(w, byte(0xe0)), _mm_setzero_si128());
                let whitespace = _mm_or_si128(_mm_or_si128(eq(9), eq(10)), eq(13));
                let controls = _mm_or_si128(_mm_andnot_si128(whitespace, c0), eq(127));

                let c2 = eq(0xc2);
                let e2 = eq(0xe2);
                let ef = eq(0xef);
                let mut leads = _mm_or_si128(_mm_or_si128(c2, e2), ef);
                if _mm_movemask_epi8(leads) != 0 {
                    let p = bytes.as_ptr().add(index * 16);
                    let second = _mm_loadu_si128(p.add(1).cast());
                    let third = _mm_loadu_si128(p.add(2).cast());
                    let second_eq = |v| _mm_cmpeq_epi8(second, byte(v));
                    let c1 = _mm_and_si128(
                        c2,
                        _mm_cmpeq_epi8(_mm_and_si128(second, byte(0xe0)), byte(0x80)),
                    );
                    let separators = _mm_and_si128(
                        _mm_and_si128(e2, second_eq(0x80)),
                        _mm_cmpeq_epi8(_mm_and_si128(third, byte(0xfe)), byte(0xa8)),
                    );
                    let fdd0_fdef = _mm_and_si128(
                        second_eq(0xb7),
                        _mm_or_si128(
                            _mm_cmpeq_epi8(_mm_and_si128(third, byte(0xf0)), byte(0x90)),
                            _mm_cmpeq_epi8(_mm_and_si128(third, byte(0xf0)), byte(0xa0)),
                        ),
                    );
                    let fff9_ffff = _mm_and_si128(
                        second_eq(0xbf),
                        _mm_and_si128(
                            _mm_cmpgt_epi8(third, byte(0xb8)),
                            _mm_cmpgt_epi8(byte(0xc0), third),
                        ),
                    );
                    let nonchars = _mm_and_si128(ef, _mm_or_si128(fdd0_fdef, fff9_ffff));
                    leads = _mm_or_si128(_mm_or_si128(c1, separators), nonchars);
                }
                (_mm_movemask_epi8(controls), _mm_movemask_epi8(leads))
            };
            if controls | leads != 0 {
                return false;
            }
        }
        !scalar_stream_fallback(&bytes[chunks.len() * 16..])
    }
    #[cfg(not(target_arch = "x86_64"))]
    !scalar_stream_fallback(bytes)
}

#[cfg(test)]
fn scalar_stream_fallback(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .enumerate()
        .any(|(i, &b)| match STREAM_CLASS[b as usize] {
            0 => false,
            1 => true,
            _ => stream_lead_needs_fallback(&bytes[i..]),
        })
}

// Only these bytes can start one of the special code points.
#[cfg(test)]
const STREAM_CLASS: [u8; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 32 {
        if i != 9 && i != 10 && i != 13 {
            table[i] = 1;
        }
        i += 1;
    }
    table[0x7f] = 1;
    table[0xc2] = 2;
    table[0xe2] = 2;
    table[0xef] = 2;
    table
};

#[inline]
#[cfg(test)]
fn stream_lead_needs_fallback(tail: &[u8]) -> bool {
    // All of these byte values can only occur as UTF-8 leading bytes.
    matches!(
        tail,
        [0xc2, 0x80..=0x9f, ..] // C1 controls
        | [0xe2, 0x80, 0xa8..=0xa9, ..] // U+2028/U+2029
        | [0xef, 0xb7, 0x90..=0xaf, ..] // U+FDD0..FDEF
        | [0xef, 0xbf, 0xb9..=0xbf, ..]
    ) // U+FFF9..FFFF
}

fn stream_plain_rtf(control: HWND, source: &str, palette: Palette) -> bool {
    // Use the native text importer for unusual control characters.
    let editable = !is_read_only(control);
    if !editable
        && source
            .bytes()
            .any(|byte| matches!(byte, 0..=8 | 11..=12 | 14..=31 | 127))
    {
        return false;
    }
    let mut rtf = live_rtf::PlainText::new(source, palette, editable);
    stream_from(control, SF_RTF, &mut |buffer| rtf.read(buffer)).is_ok() && rtf.finished()
}

fn stream_from<F>(control: HWND, flags: WPARAM, read: &mut F) -> std::io::Result<()>
where
    F: FnMut(&mut [MaybeUninit<u8>]) -> usize,
{
    let mut stream = EditStream {
        cookie: ptr::from_mut(read) as usize,
        error: 0,
        callback: read_stream::<F>,
    };
    unsafe {
        SendMessageW(
            control,
            EM_STREAMIN,
            flags,
            ptr::from_mut(&mut stream) as LPARAM,
        );
    }
    let error = stream.error;
    if error != 0 {
        return Err(std::io::Error::from_raw_os_error(error as i32));
    }
    Ok(())
}

struct StreamInput<'a> {
    remaining: &'a str,
    normalize_newlines: bool,
}

impl StreamInput<'_> {
    fn read(&mut self, output: &mut [MaybeUninit<u8>]) -> usize {
        let count = self
            .remaining
            .floor_char_boundary(self.remaining.len().min(output.len()));
        let (mut text, tail) = self.remaining.split_at(count);
        self.remaining = tail;
        let mut written = 0;
        if self.normalize_newlines {
            // Keep CRLF together even when RichEdit requests a chunk ending at the CR.
            if text.ends_with('\r') {
                self.remaining = tail.strip_prefix('\n').unwrap_or(tail);
            }
            while let Some((line, rest)) = text.split_once('\r') {
                output[written..written + line.len()].write_copy_of_slice(line.as_bytes());
                written += line.len();
                output[written].write(b'\n');
                written += 1;
                text = rest.strip_prefix('\n').unwrap_or(rest);
            }
        }
        output[written..written + text.len()].write_copy_of_slice(text.as_bytes());
        written + text.len()
    }
}

unsafe extern "system" fn read_stream<F>(
    cookie: usize,
    data: *mut u8,
    amount: i32,
    read: *mut i32,
) -> u32
where
    F: FnMut(&mut [MaybeUninit<u8>]) -> usize,
{
    let input = unsafe { &mut *(cookie as *mut F) };
    let count = if amount > 0 {
        input(unsafe { slice::from_raw_parts_mut(data.cast(), amount as usize) })
    } else {
        0
    };
    unsafe { *read = count as i32 };
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

    // The viewer owns its RichEdit windows on a single UI thread. Concurrent
    // windows on Rust test threads interfere with native layout and undo.
    fn native_ui() -> std::sync::MutexGuard<'static, ()> {
        static UI: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let guard = UI.lock().unwrap_or_else(|error| error.into_inner());
        load_control().unwrap();
        guard
    }

    #[test]
    fn large_source_snapshot_preserves_projection_and_newlines() {
        for locked in [false, true] {
            for unit in 0..=127 {
                for &at in &[0, 63, 64, 78, 79, 80, 127, 128, 132] {
                    let mut sample = [b'q' as u16; 133];
                    sample[4] = 13;
                    sample[at] = unit;
                    assert_snapshot_matches_normalization(&mut sample, locked);
                }
            }

            // Symbols that trigger or resemble the reversible projection,
            // including surrogate pairs where the high surrogate happens to be
            // an escape when unpaired.
            for pair in [
                [0x00e9, 0x4e16],
                [0xd800, 0xdc00],
                [0xd83e, 0xdd80],
                [0xd800, 13],
                [0xd801, 13],
                [0xd802, 13],
                [0xd810, 0xd830],
                [0xdc00, 13],
                [0xfff9, 0xfffc],
                [0xfdd0, 0xffff],
            ] {
                for slot in 62..132 {
                    let mut sample = [b'q' as u16; 133];
                    sample[3] = 13;
                    sample[slot..slot + 2].copy_from_slice(&pair);
                    assert_snapshot_matches_normalization(&mut sample, locked);
                }
                let mut late = vec![b'q' as u16; 8197];
                late[4096] = 13;
                late[8191..8193].copy_from_slice(&pair);
                assert_snapshot_matches_normalization(&mut late, locked);
            }
        }
    }

    fn assert_snapshot_matches_normalization(sample: &mut [u16], locked: bool) {
        let mut reference = sample.to_vec();
        if locked {
            normalize_newlines(&mut reference);
        } else {
            normalize_source_units(&mut reference);
        }
        let reference = String::from_utf16_lossy(&reference);
        assert_eq!(source_from_units(sample, locked), reference);
    }

    #[test]
    fn unicode_line_separators_keep_distinct_source_values_and_visible_line_breaks() {
        let _ui = native_ui();
        let control = unsafe {
            CreateWindowExW(
                0,
                wide(CLASS).as_ptr(),
                ptr::null(),
                WS_POPUP | STYLE,
                0,
                0,
                480,
                320,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        assert!(!control.is_null());
        read_only(control, false);
        let sample = "A\u{2028}B\u{2029}C\u{b}D\u{c}E\n";
        new_text(
            control,
            sample,
            Palette::new(false),
            crate::document::DOCUMENT_LIMIT,
        );
        assert_eq!(
            source(control),
            sample,
            "raw {:?}",
            get_text_units(control, 4)
        );
        let rows: Vec<_> = (0..5)
            .map(|i| char_position(control, i * 2).unwrap().y)
            .collect();
        assert!(rows.windows(2).all(|pair| pair[0] < pair[1]), "{rows:?}");
        let selection = CharRange { start: 2, end: 3 };
        select(control, selection, false);
        unsafe { SendMessageW(control, WM_USER + 53, 0, text_length(control) as LPARAM) };
        assert!(try_replace(control, selection, &wide("oversized\u{2029}paste")).is_err());
        assert_eq!(source(control), sample);
        assert!(super::selection(control) == selection);
        unsafe { DestroyWindow(control) };
    }

    #[test]
    fn large_plain_text_stream_preserves_unicode_line_breaks_and_undo() {
        let _ui = native_ui();
        let control = unsafe {
            CreateWindowExW(
                0,
                wide(CLASS).as_ptr(),
                ptr::null(),
                WS_POPUP | STYLE,
                0,
                0,
                450,
                300,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        assert!(!control.is_null());
        let original = format!(
            "{}{}\u{2028}\u{10000}\u{2029}\u{fffc}\u{fff9}\u{fffd}\u{fdef}\u{7}\u{b}\u{c}",
            "a".repeat(4095),
            "🦀Привет\r\n世界\rX\r\r\n{\\rtf1}\tY\n".repeat(8500)
        );
        assert!(original.len() >= STREAM_TEXT_THRESHOLD);
        let expected = crate::file_edit::normalized(&original);
        read_only(control, false);
        unsafe {
            SendMessageW(
                control,
                WM_USER + 53,
                0,
                crate::document::DOCUMENT_LIMIT as LPARAM,
            );
        }
        assert!(stream_plain_rtf(control, &original, Palette::new(false)));
        assert!(
            source(control) == expected,
            "RTF stream changed the document text"
        );
        new_text(
            control,
            &original,
            Palette::new(false),
            crate::document::DOCUMENT_LIMIT,
        );

        let loaded = source(control);
        let mismatch = loaded
            .chars()
            .zip(expected.chars())
            .position(|(a, b)| a != b);
        assert_eq!(
            mismatch,
            None,
            "{:?}",
            loaded.chars().skip(4090).take(40).collect::<String>()
        );
        assert_eq!(loaded.len(), expected.len());
        let start = rich_edit_test_undo(control);
        assert_eq!(start, 0);
        replace(control, CharRange { start: 0, end: 1 }, &wide("b"));
        assert!(source(control).starts_with("baa"));
        assert_ne!(rich_edit_test_undo(control), 0);
        assert!(source(control) == expected);
        unsafe { DestroyWindow(control) };
    }

    #[test]
    fn ordinary_large_plain_import_is_literal_complete_and_preserves_editor_state() {
        let _ui = native_ui();
        let control = unsafe {
            CreateWindowExW(
                0,
                wide(CLASS).as_ptr(),
                ptr::null(),
                WS_POPUP | STYLE,
                0,
                0,
                480,
                320,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        assert!(!control.is_null());
        let original = format!(
            "{{\\rtf1 literal}}\r\n{}🙂\r{}\nTAIL\r\n",
            "x".repeat(4090),
            "{\\b буквальный} Καλημέρα 世界 e\u{301} 🦀\t\r\n\rA\n".repeat(6000)
        );
        assert!(original.len() >= STREAM_TEXT_THRESHOLD && can_stream_plain(&original));
        let expected = crate::file_edit::normalized(&original);
        for locked in [true, false] {
            read_only(control, locked);
            let palette = Palette::new(true);
            new_text(control, &original, palette, crate::document::DOCUMENT_LIMIT);
            assert_eq!(is_read_only(control), locked);
            assert_eq!(text_length(control), expected.encode_utf16().count());
            assert!(source(control) == expected);
            assert!(!has_history(control));
            select(control, CharRange { start: 0, end: 1 }, false);
            let mut appearance: CharFormat = unsafe { mem::zeroed() };
            appearance.size = size_of::<CharFormat>() as u32;
            unsafe {
                SendMessageW(
                    control,
                    WM_USER + 58,
                    SCF_SELECTION,
                    ptr::from_mut(&mut appearance) as LPARAM,
                );
            }
            assert_eq!(appearance.text_color, palette.ink);
            if !locked {
                replace(control, CharRange { start: 0, end: 1 }, &wide("A"));
                assert_ne!(rich_edit_test_undo(control), 0);
                assert!(source(control) == expected);
            }
        }
        unsafe { DestroyWindow(control) };
    }

    #[test]
    fn direct_plain_import_excludes_richedit_control_and_bom_cases() {
        for unusual in [
            "\u{feff}start",
            "x\u{7}",
            "\u{8}",
            "\u{b}",
            "\u{c}",
            "\u{1a}",
            "\u{85}",
            "\u{2028}",
            "\u{2029}",
            "\u{fdd0}",
            "\u{fdef}",
            "\u{fff9}",
            "\u{fffc}",
            "\u{ffff}",
        ] {
            assert!(!can_stream_plain(unusual), "{unusual:?}");
            if !unusual.starts_with('\u{feff}') {
                for offset in 0..32 {
                    // Exercise both split code points at SIMD boundaries and
                    // scalar tails, without making a UTF-8 byte cut.
                    let text = format!("{}{unusual}界 x\r\n", "a".repeat(offset));
                    assert!(!can_stream_plain(&text), "{text:?}");
                }
            }
        }
        // Ordinary characters with the same UTF-8 lead bytes must not
        // accidentally select the expensive RTF importer.
        assert!(can_stream_plain(&"£ ‖ ﹏ 🦀\r\n".repeat(4096)));
        assert!(can_stream_plain("{\\rtf1}\r\n\n\r\tΔ界\u{10000}"));
    }

    /// Native experiment only: cargo test --release compare_native_plain_import
    /// -- --ignored --nocapture --test-threads=1
    /// Uses an editable control, hidden before import like actual startup.
    #[test]
    #[ignore = "explicit native RichEdit import comparison"]
    fn compare_native_plain_import() {
        use windows_sys::Win32::Graphics::Gdi::UpdateWindow;
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};

        let _ui = native_ui();
        let palette = Palette::new(true);
        // A fresh control prevents mode/style/undo changes leaking into other samples.
        let make_control = || -> HWND {
            let control = unsafe {
                CreateWindowExW(
                    0,
                    wide(CLASS).as_ptr(),
                    ptr::null(),
                    WS_POPUP | STYLE,
                    0,
                    0,
                    640,
                    380,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                )
            };
            assert!(!control.is_null());
            read_only(control, false);
            assert!(!is_read_only(control));
            set_palette(control, palette);
            unsafe {
                SendMessageW(
                    control,
                    WM_USER + 53,
                    0,
                    crate::document::DOCUMENT_LIMIT as LPARAM,
                );
                SendMessageW(control, EM_SETEVENTMASK, 0, 0);
            }
            control
        };

        let paths = [
            "RTF",
            "UTF8-stream",
            "UTF16-WM",
            "UTF16-stream",
            "UTF16-SETEX-plain",
            "RTF-TOM-freeze",
            "RTF-redraw-off",
        ];
        for (label, prefix, line, size) in [
            (
                "typical-ascii",
                "ABC\r\n",
                "Literal log line C:\\path {123456} [99]\r\n",
                16 << 20,
            ),
            (
                "mixed-unicode",
                "ABC\r\n",
                "Русский, 中文, 🦀, café, e\u{301}.\r\n",
                4 << 20,
            ),
            (
                "wrapped-long-line",
                "ABC ",
                "🦀 café e\u{301} 中文 ",
                16 << 10,
            ),
            // Detect an API that interprets a literal RTF-looking plain file.
            (
                "rtf-looking-source",
                "{\\rtf1 ",
                "literal {\\b text}\\plain\t e\u{301}\r\n\r",
                16 << 10,
            ),
        ] {
            let text = format!(
                "{prefix}{}\r\nEOF",
                line.repeat((size - prefix.len() - 5) / line.len())
            );
            let expected = crate::file_edit::normalized(&text);
            let length = expected.encode_utf16().count();
            let tail = CharRange {
                start: length as i32 - 1,
                end: length as i32,
            };
            let mut medians: Vec<[Vec<f64>; 3]> =
                (0..paths.len()).map(|_| Default::default()).collect();
            for round in 0..3 {
                for step in 0..paths.len() {
                    let path = (step + round) % paths.len();
                    let control = make_control();
                    let started = std::time::Instant::now();
                    let loaded = match path {
                        0 => stream_plain_rtf(control, &text, palette),
                        1 => {
                            can_stream_plain(&text)
                                && stream_in(control, &text, SF_TEXT_UTF8).is_ok()
                        }
                        2 => {
                            let units = wide(&*expected);
                            unsafe {
                                SendMessageW(control, WM_SETTEXT, 0, units.as_ptr() as LPARAM) != 0
                            }
                        }
                        3 => can_stream_plain(&text) && stream_native_utf16(control, &expected),
                        4 => {
                            #[repr(C)]
                            struct SetText {
                                flags: u32,
                                code_page: u32,
                            }
                            const ST_UNICODE: u32 = 0x08;
                            const ST_PLAINTEXTONLY: u32 = 0x20;
                            let units = wide(&*expected);
                            let request = SetText {
                                flags: ST_UNICODE | ST_PLAINTEXTONLY,
                                code_page: 1200,
                            };
                            unsafe {
                                SendMessageW(
                                    control,
                                    WM_USER + 97,
                                    ptr::from_ref(&request) as WPARAM,
                                    units.as_ptr() as LPARAM,
                                ) == 1
                            }
                        }
                        5 => {
                            let mut loaded = false;
                            format_without_undo(control, || {
                                loaded = stream_plain_rtf(control, &text, palette)
                            });
                            loaded
                        }
                        6 => unsafe {
                            SendMessageW(control, WM_SETREDRAW, 0, 0);
                            let loaded = stream_plain_rtf(control, &text, palette);
                            SendMessageW(control, WM_SETREDRAW, 1, 0);
                            loaded
                        },
                        _ => unreachable!(),
                    };
                    unsafe { SendMessageW(control, 0x00cd, 0, 0) }; // EM_EMPTYUNDOBUFFER
                    let import_ms = started.elapsed().as_secs_f64() * 1000.0;
                    unsafe {
                        ShowWindow(control, SW_SHOWNOACTIVATE);
                        UpdateWindow(control);
                    };
                    let paint_ms = started.elapsed().as_secs_f64() * 1000.0;
                    // Go straight to the tail before reading the complete document.
                    select(control, tail, true);
                    let tail_reachable = selection(control) == tail
                        && char_position(control, tail.start).is_some()
                        && get_text(control, 2) == "F"; // GT_SELECTION
                    let tail_ms = started.elapsed().as_secs_f64() * 1000.0;
                    let exact = loaded
                        && tail_reachable
                        && text_length(control) == length
                        && source(control) == expected;
                    let clean_undo = !has_history(control);
                    let mut appearance: CharFormat = unsafe { mem::zeroed() };
                    appearance.size = size_of::<CharFormat>() as u32;
                    select(control, CharRange { start: 0, end: 1 }, false);
                    unsafe {
                        SendMessageW(
                            control,
                            WM_USER + 58,
                            SCF_SELECTION,
                            ptr::from_mut(&mut appearance) as LPARAM,
                        );
                    }
                    let style_ok = appearance.text_color == palette.ink && appearance.height > 0;
                    let undo_ok = if exact && clean_undo {
                        replace(control, tail, &wide("Z"));
                        select(control, tail, false);
                        let edited = get_text(control, 2) == "Z";
                        let undone = rich_edit_test_undo(control) != 0;
                        select(control, tail, false);
                        edited && undone && get_text(control, 2) == "F"
                    } else {
                        false
                    };
                    let valid = exact && style_ok && undo_ok && !is_read_only(control);
                    println!(
                        "{label} {} bytes {}: import={import_ms:.1} ms paint={paint_ms:.1} ms tail={tail_ms:.1} ms exact={exact} style={style_ok} undo={undo_ok}",
                        text.len(),
                        paths[path],
                    );
                    unsafe { DestroyWindow(control) };
                    if path == 0 {
                        assert!(valid, "Production RTF path changed {label}");
                    }
                    if round != 0 && valid {
                        medians[path][0].push(import_ms);
                        medians[path][1].push(paint_ms);
                        medians[path][2].push(tail_ms);
                    }
                }
            }
            for (path, samples) in medians.iter().enumerate() {
                if samples[0].len() == 2 {
                    let median = |index: usize| (samples[index][0] + samples[index][1]) / 2.0;
                    println!(
                        "{label} {} median: import={:.1} ms, paint={:.1} ms, tail={:.1} ms",
                        paths[path],
                        median(0),
                        median(1),
                        median(2),
                    );
                }
            }
        }
    }

    fn stream_native_utf16(control: HWND, text: &str) -> bool {
        const SF_TEXT: WPARAM = 0x0001;
        const SF_UNICODE: WPARAM = 0x0010;
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut remaining = units.as_slice();
        stream_from(control, SF_TEXT | SF_UNICODE, &mut |output| {
            let mut n = remaining.len().min(output.len() / 2);
            // Callback boundaries must not split a surrogate pair.
            if n > 0 && n < remaining.len() && matches!(remaining[n - 1], 0xd800..=0xdbff) {
                n -= 1;
            }
            let (now, later) = remaining.split_at(n);
            remaining = later;
            // Windows is little-endian. No terminator for a sized stream.
            let bytes = unsafe { slice::from_raw_parts(now.as_ptr().cast::<u8>(), n * 2) };
            output[..bytes.len()].write_copy_of_slice(bytes);
            bytes.len()
        })
        .is_ok()
            && remaining.is_empty()
    }

    /// Optional, bounded native Windows experiment; no external files or APIs.
    #[test]
    #[ignore = "experimental UTF-8 RTF encodings; not a production route"]
    fn compare_native_utf8_rtf() {
        let _ui = native_ui();
        let palette = Palette::new(true);
        let half_line = "Привет κόσμε 世界 🦀👨‍👩‍👧‍👦 café e\u{301} Ελληνικά \u{200f}  € £ ";
        let literal =
            format!("{{\\rtf1 }}\r\n{half_line} {{\\b not formatting}}\t #99\rLine\r\r\n");
        let routes = [
            ("plain-rtf-reference", false, false, false),
            ("urtf8-Rtf", true, false, false),
            ("urtf8-CpUtf8", true, true, false),
            ("ansicpg65001-CpUtf8", false, true, true),
            ("ansicpg65001-Rtf", false, false, true),
        ];
        for (size, words) in [(4096, literal.as_str()), (4 << 20, literal.as_str())] {
            let text = format!("{}\nEOF", words.repeat((size - 4) / words.len()));
            let expected = crate::file_edit::normalized(&text);
            assert!(can_stream_plain(&text));
            let native_length = expected.encode_utf16().count();
            for run in 0..3 {
                for step in 0..routes.len() {
                    let path = (run + step) % routes.len();
                    let (name, urtf, use_utf8_cp, font_cp) = routes[path];
                    let control = unsafe {
                        CreateWindowExW(
                            0,
                            wide(CLASS).as_ptr(),
                            ptr::null(),
                            WS_POPUP | STYLE,
                            0,
                            0,
                            640,
                            380,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null(),
                        )
                    };
                    assert!(!control.is_null());
                    read_only(control, false);
                    set_palette(control, palette);
                    unsafe {
                        SendMessageW(
                            control,
                            WM_USER + 53,
                            0,
                            crate::document::DOCUMENT_LIMIT as LPARAM,
                        )
                    };
                    let start = std::time::Instant::now();
                    let (loaded, bytes) = if path == 0 {
                        (stream_plain_rtf(control, &text, palette), 0)
                    } else {
                        let rtf = prototype_urtf(&text, palette, urtf, font_cp).unwrap();
                        let cp = if use_utf8_cp { (65001 << 16) | 0x20 } else { 0 };
                        (stream_in(control, &rtf, SF_RTF | cp).is_ok(), rtf.len())
                    };
                    let ms = start.elapsed().as_secs_f64() * 1000.0;
                    let tail = CharRange {
                        start: native_length as i32 - 1,
                        end: native_length as i32,
                    };
                    select(control, tail, true);
                    let includes_tail = selection(control) == tail && get_text(control, 2) == "F";
                    let loaded_text = source(control);
                    let exact = loaded
                        && includes_tail
                        && native_length == text_length(control)
                        && loaded_text == expected;
                    let mut appearance: CharFormat = unsafe { mem::zeroed() };
                    appearance.size = size_of::<CharFormat>() as u32;
                    select(control, CharRange { start: 0, end: 1 }, false);
                    unsafe {
                        SendMessageW(
                            control,
                            WM_USER + 58,
                            SCF_SELECTION,
                            ptr::from_mut(&mut appearance) as LPARAM,
                        )
                    };
                    let palette_ok = appearance.text_color == palette.ink;
                    println!(
                        "{name} {} input / {bytes} RTF bytes, run {run}, {ms:.1}ms, native-accepted={loaded}, exact={exact}, palette={palette_ok}",
                        text.len(),
                    );
                    if !exact {
                        let at = loaded_text
                            .chars()
                            .zip(expected.chars())
                            .position(|(a, b)| a != b)
                            .unwrap_or(0);
                        println!(
                            "  first mismatch at {at}: got {:?}, want {:?}",
                            loaded_text.chars().skip(at).take(16).collect::<String>(),
                            expected.chars().skip(at).take(16).collect::<String>()
                        );
                    }
                    unsafe { DestroyWindow(control) };
                    if path == 0 {
                        assert!(exact && palette_ok);
                    }
                }
            }
        }
        // The prototype never calls these experimental RTF parsers for input
        // requiring RichEdit's reversible projection or BOM handling.
        for unusual in [
            "\u{feff} literal",
            "\u{2029}",
            "\u{2028}",
            "\u{fdef}",
            "\u{8}",
            "\u{fff9}",
        ] {
            assert!(prototype_urtf(unusual, palette, true, false).is_none());
        }
    }

    fn prototype_urtf(source: &str, palette: Palette, urtf: bool, font_cp: bool) -> Option<String> {
        if !can_stream_plain(source) {
            return None;
        }
        let mut baseline_header = live_rtf::PlainText::new("", palette, true);
        let mut header_bytes = [MaybeUninit::uninit(); 1024];
        let mut header = String::new();
        while !baseline_header.finished() {
            let count = baseline_header.read(&mut header_bytes);
            let bytes = unsafe { slice::from_raw_parts(header_bytes.as_ptr().cast::<u8>(), count) };
            header.push_str(std::str::from_utf8(bytes).unwrap());
        }
        let header = header.strip_suffix("\\par}").unwrap();
        let mut document = if urtf {
            // Document-wide UTF-8 encoding, per ITextDocument::Open format docs.
            header.replacen("\\rtf1\\ansi\\ansicpg1252", "\\urtf8", 1)
        } else {
            header
                .replacen("\\ansicpg1252", "\\ansicpg65001", 1)
                .replacen(
                    "\\f0\\fnil ",
                    if font_cp {
                        "\\f0\\fnil\\cpg65001 "
                    } else {
                        "\\f0\\fnil "
                    },
                    1,
                )
        };
        document.reserve(source.len());
        let mut tail = source;
        while let Some(at) = tail
            .bytes()
            .position(|b| matches!(b, b'\\' | b'{' | b'}' | b'\r' | b'\n' | b'\t'))
        {
            let bytes = tail.as_bytes();
            document.push_str(&tail[..at]);
            let (literal, advance) = match bytes[at] {
                b'\\' => ("\\\\", 1),
                b'{' => ("\\{", 1),
                b'}' => ("\\}", 1),
                b'\t' => ("\\tab ", 1),
                b'\r' if bytes.get(at + 1) == Some(&b'\n') => ("\\par\n", 2),
                b'\r' | b'\n' => ("\\par\n", 1),
                _ => unreachable!(),
            };
            document.push_str(literal);
            tail = &tail[at + advance..];
        }
        document.push_str(tail);
        document.push_str("\\par}");
        Some(document)
    }

    #[test]
    #[ignore = "experimental TOM text insertion; no file API is used"]
    fn compare_native_tom_range_insert() {
        use windows_sys::Win32::Graphics::Gdi::UpdateWindow;
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};

        let _ui = native_ui();
        let palette = Palette::new(true);
        let routes = ["RTF", "TOM-range", "TOM-frozen"];
        for (size, line) in [
            (
                1 << 20,
                "Ordinary line on disk with path C:\\long\\file.txt and {braces} [0123456789].\r\n",
            ),
            (
                4 << 20,
                "Ordinary line on disk with path C:\\long\\file.txt and {braces} [0123456789].\r\n",
            ),
            (
                128 << 10,
                "Строка, Ελληνικά, 中文, 🦀, café e\u{301} and \t literal.\r\n\r",
            ),
        ] {
            let text = format!(
                "{{\\rtf1 literal}}\r\n{}\r\nEOF",
                line.repeat((size - 25) / line.len())
            );
            assert!(can_stream_plain(&text));
            let expected = crate::file_edit::normalized(&text);
            let native_length = expected.encode_utf16().count();
            let tail = CharRange {
                start: native_length as i32 - 1,
                end: native_length as i32,
            };
            let mut timings: [[f64; 3]; 3] = [[f64::NAN; 3]; 3];
            for (round, timings) in timings.iter_mut().enumerate() {
                for step in 0..routes.len() {
                    let path = (step + round) % routes.len();
                    println!("begin {} {} run {round}", routes[path], text.len());
                    let control = unsafe {
                        CreateWindowExW(
                            0,
                            wide(CLASS).as_ptr(),
                            ptr::null(),
                            WS_POPUP | STYLE,
                            0,
                            0,
                            640,
                            380,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null(),
                        )
                    };
                    assert!(!control.is_null());
                    read_only(control, false);
                    set_palette(control, palette);
                    unsafe {
                        SendMessageW(
                            control,
                            WM_USER + 53,
                            0,
                            crate::document::DOCUMENT_LIMIT as LPARAM,
                        );
                        SendMessageW(control, EM_SETEVENTMASK, 0, 0);
                    };
                    let start = std::time::Instant::now();
                    let loaded = match path {
                        0 => stream_plain_rtf(control, &text, palette),
                        1 => insert_tom_bstr(control, &text),
                        _ => {
                            let mut loaded = false;
                            format_without_undo(control, || {
                                loaded = insert_tom_bstr(control, &text)
                            });
                            loaded
                        }
                    };
                    unsafe { SendMessageW(control, 0x00cd, 0, 0) };
                    let imported_ms = start.elapsed().as_secs_f64() * 1000.0;
                    unsafe {
                        ShowWindow(control, SW_SHOWNOACTIVATE);
                        UpdateWindow(control);
                    };
                    let painted_ms = start.elapsed().as_secs_f64() * 1000.0;
                    select(control, tail, true);
                    let can_reach_tail = selection(control) == tail
                        && char_position(control, tail.start).is_some()
                        && get_text(control, 2) == "F";
                    let tail_ms = start.elapsed().as_secs_f64() * 1000.0;
                    let exact = loaded
                        && can_reach_tail
                        && text_length(control) == native_length
                        && source(control) == expected;
                    let mut appearance: CharFormat = unsafe { mem::zeroed() };
                    appearance.size = size_of::<CharFormat>() as u32;
                    select(control, CharRange { start: 0, end: 1 }, false);
                    unsafe {
                        SendMessageW(
                            control,
                            WM_USER + 58,
                            SCF_SELECTION,
                            ptr::from_mut(&mut appearance) as LPARAM,
                        );
                    }
                    let style = appearance.text_color == palette.ink && appearance.height > 0;
                    let undo = if exact && !has_history(control) {
                        replace(control, tail, &wide("Z"));
                        select(control, tail, false);
                        let edited = get_text(control, 2) == "Z";
                        let undone = rich_edit_test_undo(control) != 0;
                        select(control, tail, false);
                        edited && undone && get_text(control, 2) == "F"
                    } else {
                        false
                    };
                    let valid = exact && style && undo && !is_read_only(control);
                    println!(
                        "{} {} bytes: import={imported_ms:.1}ms paint={painted_ms:.1}ms tail={tail_ms:.1}ms exact={exact} style={style} undo={undo}",
                        routes[path],
                        text.len()
                    );
                    if valid {
                        timings[path] = tail_ms;
                    }
                    unsafe { DestroyWindow(control) };
                    if path == 0 {
                        assert!(valid, "RTF control experiment must reproduce baseline");
                    }
                }
            }
            for (path, route) in routes.iter().enumerate() {
                let a = timings[1][path];
                let b = timings[2][path];
                println!(
                    "{route}, {} bytes, tail median={:.1}ms",
                    text.len(),
                    (a + b) / 2.0
                );
            }
        }
    }

    fn insert_tom_bstr(control: HWND, source: &str) -> bool {
        use windows_sys::Win32::Foundation::{SysAllocStringLen, SysFreeString};
        use windows_sys::core::BSTR;

        type Range = unsafe extern "system" fn(Interface, i32, i32, *mut Interface) -> i32;
        type SetText = unsafe extern "system" fn(Interface, BSTR) -> i32;
        let Some(document) = text_document(control) else {
            return false;
        };
        let units: Vec<u16> = crate::file_edit::normalized(source)
            .encode_utf16()
            .map(|u| if u == 10 { 13 } else { u })
            .collect();
        let Some(length) = u32::try_from(units.len()).ok() else {
            return false;
        };
        // SAFETY: ITextDocument::Range is slot 24, ITextRange::SetText
        // is slot 8 (including IUnknown and IDispatch, see SDK tom.h).
        // Get a degenerate range from the new *memory-only* control.
        // SetText borrows the allocated BSTR; no TOM Open/Save is called.
        unsafe {
            let range_fn: Range = mem::transmute(*(*document.0).add(24));
            let mut range = ptr::null_mut();
            if range_fn(document.0, 0, 0, &mut range) < 0 || range.is_null() {
                return false;
            }
            let range = TomInterface(range);
            let set_text: SetText = mem::transmute(*(*range.0).add(8));
            let bstr = SysAllocStringLen(units.as_ptr(), length);
            if bstr.is_null() {
                return false;
            }
            let hr = set_text(range.0, bstr);
            SysFreeString(bstr);
            if hr < 0 {
                println!("ITextRange::SetText HRESULT = 0x{:08x}", hr as u32);
            }
            hr >= 0
        }
    }

    fn rich_edit_test_undo(control: HWND) -> isize {
        unsafe { SendMessageW(control, 0x00c7, 0, 0) } // EM_UNDO
    }

    #[test]
    fn cursor_counts_logical_paragraphs_and_unicode_through_soft_wraps() {
        let _ui = native_ui();
        let control = unsafe {
            CreateWindowExW(
                0,
                wide(CLASS).as_ptr(),
                ptr::null(),
                WS_POPUP | STYLE,
                0,
                0,
                130,
                300,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        assert!(!control.is_null());
        let first = "word ".repeat(100);
        new_text(
            control,
            &format!("{first}\r\n🦀Z\r\n"),
            Palette::new(false),
            crate::document::DOCUMENT_LIMIT,
        );
        let second = first.len() as i32 + 1;
        assert!(unsafe { SendMessageW(control, 0x00ba, 0, 0) } > 3); // wrapped display rows
        let measure = |start, end| {
            let current = cursor(control, CharRange { start, end });
            (current.line, current.column, current.selected)
        };
        assert_eq!(measure(second, second), (2, 1, 0));
        assert_eq!(measure(second, second + 2), (2, 2, 1));
        assert_eq!(measure(second + 4, second + 4), (3, 1, 0));
        unsafe { DestroyWindow(control) };
    }

    #[test]
    fn replacing_live_formatting_with_reading_preserves_native_table_positions() {
        use crate::{
            document::Document,
            rtf::{Theme, render},
        };

        let _ui = native_ui();
        let control = unsafe {
            CreateWindowExW(
                0,
                wide(CLASS).as_ptr(),
                wide("").as_ptr(),
                WS_POPUP | STYLE,
                0,
                0,
                450,
                300,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        assert!(!control.is_null());
        let source = "# Intro\n\n| First | Second |\n| --- | ---: |\n| A long left cell that must wrap before the right cell begins | [Jump](#after) |\n\n## After";
        let document = Document::untitled(true);
        let view = render(&document, source, Theme::Dark, 5400);
        let palette = Palette::new(true);
        read_only(control, false);
        new_text(control, source, palette, crate::document::DOCUMENT_LIMIT);
        let left_cell = source.find("A long").unwrap() as i32;
        set_paragraph(
            control,
            CharRange {
                start: left_cell,
                end: left_cell,
            },
            0,
            2000,
            100,
            false,
        );
        set_style(
            control,
            CharRange {
                start: left_cell,
                end: left_cell + 6,
            },
            Style {
                hidden: true,
                ..Style::default()
            },
            palette,
        );
        read_only(control, true);
        show(
            control,
            &view.rtf,
            palette.paper,
            view.links.iter().map(|link| CharRange {
                start: link.start,
                end: link.end,
            }),
        )
        .unwrap();

        assert_eq!(get_text(control, 4).matches('\u{fff9}').count(), 2);
        let raw = get_text_units(control, 4);
        let displayed = search_units(control);
        assert_eq!(displayed.len(), raw.len());
        for (source, normalized) in raw.into_iter().zip(&displayed) {
            if matches!(source, 0xfff9 | 0xfffb | 0x0007) {
                assert_eq!(*normalized, 0x0009);
            }
        }
        let link = &view.links[0];
        assert_eq!(
            String::from_utf16_lossy(&displayed[link.start as usize..link.end as usize]),
            "Jump",
        );
        let next = view
            .anchors
            .iter()
            .find(|anchor| anchor.id == "after")
            .unwrap();
        assert_eq!(
            String::from_utf16_lossy(&displayed[next.position as usize..]),
            "After"
        );
        let jump = char_position(control, link.start).unwrap();
        let search = search_text(control);
        let wrapping = search.find("right cell").unwrap() as i32;
        let right = char_position(control, wrapping).unwrap();
        assert!(jump.x > right.x + 100);
        assert!(jump.y < right.y);
        assert!(char_position(control, next.position).unwrap().y > right.y);
        unsafe { DestroyWindow(control) };
    }

    #[test]
    fn reading_images_and_explicit_anchors_preserve_native_character_positions() {
        use crate::{
            document::Document,
            rtf::{self, Theme},
        };

        let _ui = native_ui();
        let control = unsafe {
            CreateWindowExW(
                0,
                wide(CLASS).as_ptr(),
                ptr::null(),
                WS_POPUP | STYLE,
                0,
                0,
                450,
                480,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        assert!(!control.is_null());
        let md = concat!(
            "<a id=\"top\" name=\"legacy\"></a>\n\n",
            "A![photo](docs/readme/features.png)B\n\n",
            "| Photo | Link |\n|---|---|\n",
            "| ![photo](docs/readme/features.png) | [Go](#section) |\n",
            "| ![Fallback](missing-pic.png) | 🦀 |\n\n",
            "<h2 id=\"section\">Section</h2>\n",
        );
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("image-test.md");
        let doc = Document::from_source(md.into(), Some(path));
        let view = rtf::render(&doc, md, Theme::Light, 5400);
        show(control, &view.rtf, Palette::new(false).paper, []).unwrap();
        let raw = get_text_units(control, 4);
        assert_eq!(raw.iter().filter(|&&c| c == 0xfffc).count(), 2);
        assert!(String::from_utf16_lossy(&raw).contains("Fallback"));
        let link = &view.links[0];
        assert_eq!(
            String::from_utf16_lossy(&raw[link.start as usize..link.end as usize]),
            "Go"
        );
        for id in ["top", "legacy", "section"] {
            let anchor = view.anchors.iter().find(|anchor| anchor.id == id).unwrap();
            if id == "section" {
                assert!(
                    String::from_utf16_lossy(&raw[anchor.position as usize..])
                        .starts_with("Section")
                );
            } else {
                assert_eq!(anchor.position, 0);
            }
        }
        assert_ne!(
            unsafe { GetWindowLongW(control, GWL_STYLE) } & ES_READONLY,
            0
        );
        unsafe { DestroyWindow(control) };
    }

    #[test]
    fn search_normalization_keeps_object_and_utf16_offsets() {
        let mut text = [
            0xfff9, 0x0007, 0xd83e, 0xdd80, 0xfffc, 0x000d, 0xfffb, 0xdc00, 0xd800,
        ];
        normalize_search_units(&mut text);
        assert_eq!(
            text,
            [
                0x0009, 0x0009, 0xd83e, 0xdd80, 0xfffc, 0x000a, 0x0009, 0xfffd, 0xfffd
            ],
        );
    }

    #[test]
    fn formatted_markdown_preserves_trailing_newlines_on_open_and_restyle() {
        let _ui = native_ui();
        let control = unsafe {
            CreateWindowExW(
                0,
                wide(CLASS).as_ptr(),
                ptr::null(),
                WS_POPUP | STYLE,
                0,
                0,
                350,
                200,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        assert!(!control.is_null());
        read_only(control, false);
        let palette = Palette::new(false);
        for ending in ["", "\n", "\n\n"] {
            let expected = format!("# Heading\n**bold** 🦀{ending}");
            let lines = crate::live_markdown::lines(&expected);
            let render = |target| {
                live_rtf::render(&lines, None, palette, target, |_, _| live_rtf::Paragraph {
                    indent: 0,
                    height: 0,
                    padding: 0,
                    collapsed: false,
                })
            };
            new_styled_text(control, &render(live_rtf::ImportTarget::Document), palette).unwrap();
            assert_eq!(source(control), expected, "opening a document");
            restyle_rtf(control, &render(live_rtf::ImportTarget::Selection)).unwrap();
            assert_eq!(source(control), expected, "restyling a selection");
        }
        unsafe { DestroyWindow(control) };
    }

    #[test]
    fn bulk_restyle_preserves_text_and_native_undo() {
        let _ui = native_ui();
        let control = unsafe {
            CreateWindowExW(
                0,
                wide(CLASS).as_ptr(),
                wide("").as_ptr(),
                WS_POPUP | STYLE,
                0,
                0,
                350,
                200,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        assert!(!control.is_null());
        read_only(control, false);
        new_text(
            control,
            "One\nTwo 🦀\n\n",
            Palette::new(false),
            crate::document::DOCUMENT_LIMIT,
        );
        replace(control, CharRange { start: 3, end: 3 }, &wide(" A"));
        replace(control, CharRange { start: 9, end: 9 }, &wide(" B"));
        restyle_rtf(
            control,
            r"{\rtf1\ansi\uc1\pard\plain\v One\v0  A\par Two B \u-10178?\u-8832?\par\par}",
        )
        .unwrap();
        assert_eq!(source(control), "One A\nTwo B 🦀\n\n");
        assert_eq!(get_text(control, 8), " A\nTwo B 🦀\n\n");
        unsafe {
            SendMessageW(control, 0x00c7, 0, 0);
        }; // EM_UNDO
        assert_eq!(source(control), "One A\nTwo 🦀\n\n");
        unsafe {
            SendMessageW(control, 0x00c7, 0, 0);
        };
        assert_eq!(source(control), "One\nTwo 🦀\n\n");
        unsafe {
            SendMessageW(control, WM_USER + 84, 0, 0);
        }; // EM_REDO
        assert_eq!(source(control), "One A\nTwo 🦀\n\n");
        unsafe { DestroyWindow(control) };
    }

    #[test]
    fn live_formatting_keeps_hidden_source_and_does_not_add_an_undo_action() {
        let _ui = native_ui();
        let control = unsafe {
            CreateWindowExW(
                0,
                wide(CLASS).as_ptr(),
                wide("").as_ptr(),
                WS_POPUP | STYLE,
                0,
                0,
                350,
                200,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        assert!(!control.is_null());
        let palette = Palette::new(false);
        read_only(control, false);
        new_text(
            control,
            "# 🦀\n\nSecond",
            palette,
            crate::document::DOCUMENT_LIMIT,
        );
        let mut formatted = false;
        format_without_undo(control, || {
            formatted = true;
            set_style(
                control,
                CharRange { start: 0, end: 2 },
                Style {
                    hidden: true,
                    ..Style::default()
                },
                palette,
            );
        });
        assert!(formatted);
        assert_eq!(get_text(control, 8), "🦀\n\nSecond"); // GT_NOHIDDENTEXT
        format_without_undo(control, || {
            set_style(
                control,
                CharRange { start: 0, end: 2 },
                Style::default(),
                palette,
            );
        });
        assert_eq!(get_text(control, 8), "# 🦀\n\nSecond");
        assert_eq!(source(control), "# 🦀\n\nSecond");
        assert_eq!(unsafe { SendMessageW(control, 0x00c6, 0, 0) }, 0); // EM_CANUNDO
        unsafe { DestroyWindow(control) };
    }
}
