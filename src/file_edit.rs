mod transaction;

use std::{
    borrow::Cow,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
    ptr,
    time::{SystemTime, UNIX_EPOCH},
};

use similar::algorithms::{Capture, Compact, Replace, histogram};

use crate::{
    document::{
        Document, document_limit, read_limited, unsafe_windows_path, validates_new_text_format,
    },
    rich_edit::wide,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ, GetFileInformationByHandle,
    MoveFileExW, ReplaceFileW,
};

pub fn normalized(source: &str) -> Cow<'_, str> {
    if !source.contains('\r') {
        return Cow::Borrowed(source);
    }
    let mut output = String::with_capacity(source.len());
    let mut rest = source;
    while let Some((line, next)) = rest.split_once('\r') {
        output.push_str(line);
        output.push('\n');
        rest = next.strip_prefix('\n').unwrap_or(next);
    }
    output.push_str(rest);
    Cow::Owned(output)
}

/// Compare an editor snapshot with the on-disk line endings without allocating
/// a normalized copy of the whole original for each edit.
pub fn matches_normalized(mut original: &str, mut editor: &str) -> bool {
    while let Some((line, remaining)) = original.split_once('\r') {
        let Some(next) = editor
            .strip_prefix(line)
            .and_then(|tail| tail.strip_prefix('\n'))
        else {
            return false;
        };
        editor = next;
        original = remaining.strip_prefix('\n').unwrap_or(remaining);
    }
    original == editor
}

fn ending_at(line: &str) -> &str {
    if line.ends_with("\r\n") {
        "\r\n"
    } else if line.ends_with('\r') {
        "\r"
    } else if line.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

fn source_lines(source: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut offset = 0;
    let bytes = source.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' || (byte == b'\r' && bytes.get(index + 1) != Some(&b'\n')) {
            lines.push(&source[offset..=index]);
            offset = index + 1;
        }
    }
    lines.push(&source[offset..]);
    lines
}

fn restore_endings(original: &str, edited: &str) -> String {
    let old = source_lines(original);
    let preferred = old
        .iter()
        .map(|line| ending_at(line))
        .find(|ending| !ending.is_empty())
        .unwrap_or("\r\n");
    let new: Vec<_> = edited.split('\n').collect();

    // Align unchanged blocks across all edits. In a changed block, retain the
    // old endings for replaced lines and use the document default for additions.
    let contents: Vec<_> = old
        .iter()
        .map(|line| &line[..line.len() - ending_at(line).len()])
        .collect();
    let mut changes = Compact::new(Replace::new(Capture::new()), &contents[..], &new[..]);
    histogram::diff(
        &mut changes,
        &contents[..],
        0..contents.len(),
        &new[..],
        0..new.len(),
    )
    .unwrap();
    let mut output = String::with_capacity(edited.len());
    for operation in changes.into_inner().into_inner().into_ops() {
        let old_range = operation.old_range();
        for (offset, index) in operation.new_range().enumerate() {
            output.push_str(new[index]);
            if index + 1 < new.len() {
                let ending = old_range
                    .clone()
                    .nth(offset)
                    .map(|i| ending_at(old[i]))
                    .filter(|e| !e.is_empty())
                    .unwrap_or(preferred);
                output.push_str(ending);
            }
        }
    }
    output
}

fn encode_utf16(source: &str, little_endian: bool) -> Vec<u8> {
    let (bom, low_byte) = if little_endian {
        ([0xff, 0xfe], 0)
    } else {
        ([0xfe, 0xff], 1)
    };
    if source.is_ascii() {
        let mut bytes = vec![0; 2 + source.len() * 2];
        bytes[..2].copy_from_slice(&bom);
        for (pair, &byte) in bytes[2..]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(source.as_bytes())
        {
            pair[low_byte] = byte;
        }
        return bytes;
    }

    // One output buffer, no intermediate UTF-16 allocation or per-byte
    // flattening iterator. UTF-16 can need up to twice the UTF-8 byte length.
    let mut bytes = Vec::with_capacity(2 + source.len());
    bytes.extend_from_slice(&bom);
    for unit in source.encode_utf16() {
        bytes.extend_from_slice(&if little_endian {
            unit.to_le_bytes()
        } else {
            unit.to_be_bytes()
        });
    }
    bytes
}

fn encode<'a>(source: &'a str, encoding: &str) -> Cow<'a, [u8]> {
    match encoding {
        "UTF-16 LE" => Cow::Owned(encode_utf16(source, true)),
        "UTF-16 BE" => Cow::Owned(encode_utf16(source, false)),
        "UTF-8 BOM" => {
            let mut bytes = Vec::with_capacity(3 + source.len());
            bytes.extend_from_slice(&[0xef, 0xbb, 0xbf]);
            bytes.extend_from_slice(source.as_bytes());
            Cow::Owned(bytes)
        }
        _ => Cow::Borrowed(source.as_bytes()),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SaveEncoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

impl SaveEncoding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
        }
    }
}

pub fn save(document: &Document, path: &Path, text: &str) -> Result<Document, String> {
    save_in_encoding(document, path, text, document.encoding)
}

pub fn save_with_encoding(
    document: &Document,
    path: &Path,
    text: &str,
    encoding: SaveEncoding,
) -> Result<Document, String> {
    save_in_encoding(document, path, text, encoding.label())
}

fn save_in_encoding(
    document: &Document,
    path: &Path,
    text: &str,
    encoding: &'static str,
) -> Result<Document, String> {
    if unsafe_windows_path(path) {
        return Err("Choose a regular filename instead of a Windows device name.".into());
    }
    let original = encode(&document.source, document.encoding);
    write(
        document,
        path,
        text,
        Some(original.as_ref()),
        true,
        encoding,
    )
}

pub fn save_as(document: &Document, path: &Path, text: &str) -> Result<Document, String> {
    save_as_in_encoding(document, path, text, document.encoding)
}

pub fn save_as_with_encoding(
    document: &Document,
    path: &Path,
    text: &str,
    encoding: SaveEncoding,
) -> Result<Document, String> {
    // A selected spelling or alias of the source must use the document's
    // opening snapshot, never a fresh snapshot of externally changed data.
    if document
        .path
        .as_deref()
        .is_some_and(|old| crate::same_file(old, path))
    {
        return save_with_encoding(document, path, text, encoding);
    }
    save_as_in_encoding(document, path, text, encoding.label())
}

fn save_as_in_encoding(
    document: &Document,
    path: &Path,
    text: &str,
    encoding: &'static str,
) -> Result<Document, String> {
    if unsafe_windows_path(path) {
        return Err("Choose a regular filename instead of a Windows device name.".into());
    }
    let limit = document_limit(path);
    let original = match fs::metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= limit => {
            Some(read_limited(path, limit).map_err(|error| error.to_string())?)
        }
        Ok(_) => {
            return Err("Choose a regular destination file within the document size limit.".into());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.to_string()),
    };
    write(document, path, text, original.as_deref(), false, encoding)
}

pub(crate) fn file_information(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = std::mem::MaybeUninit::uninit();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { info.assume_init() })
}

fn verify_original(file: &mut File, original: &[u8]) -> io::Result<()> {
    let conflict =
        || io::Error::other("The file changed on disk. Your edits are still open in this tab.");
    if file.metadata()?.len() != original.len() as u64 {
        return Err(conflict());
    }
    let mut buffer = vec![0; 128 * 1024];
    for expected in original.chunks(buffer.len()) {
        let actual = &mut buffer[..expected.len()];
        file.read_exact(actual)?;
        if actual != expected {
            return Err(conflict());
        }
    }
    if file.read(&mut buffer[..1])? != 0 {
        return Err(conflict());
    }
    Ok(())
}

fn write(
    document: &Document,
    path: &Path,
    text: &str,
    original: Option<&[u8]>,
    from_open_document: bool,
    encoding: &'static str,
) -> Result<Document, String> {
    let source = match document.line_endings {
        "Mixed" if matches_normalized(&document.source, text) => {
            Cow::Borrowed(document.source.as_str())
        }
        "Mixed" => Cow::Owned(restore_endings(&document.source, text)),
        "LF" => Cow::Borrowed(text),
        "CR" => Cow::Owned(text.replace('\n', "\r")),
        _ => Cow::Owned(text.replace('\n', "\r\n")),
    };
    if !validates_new_text_format(path, &source) {
        return Err("The edited text contains binary control characters.".into());
    }
    let bytes = if let Some(original) = original.filter(|_| {
        from_open_document
            && encoding == document.encoding
            && matches!(document.encoding, "UTF-16 LE" | "UTF-16 BE" | "UTF-8 BOM")
            && (std::ptr::eq(document.source.as_str(), source.as_ref())
                || document.source.as_bytes() == source.as_bytes())
    }) {
        Cow::Borrowed(original)
    } else {
        encode(&source, encoding)
    };
    let limit = document_limit(path);
    if bytes.len() as u64 > limit {
        return Err(format!(
            "The edited file exceeds the {} MiB document limit.",
            limit / (1024 * 1024)
        ));
    }
    // Follow an existing symbolic link and replace the target beside its data.
    let target = if original.is_some() {
        fs::canonicalize(path).map_err(|error| error.to_string())?
    } else {
        path.to_owned()
    };
    let existing = if let Some(original) = original {
        let handle = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .open(&target)
            .map_err(|error| error.to_string())?;
        let info = file_information(&handle).map_err(|error| error.to_string())?;
        if info.nNumberOfLinks > 1 {
            transaction::save_linked(handle, info, &target, original, &bytes)
                .map_err(|error| format!("{error} Use Save As to save a separate copy."))?;
            return Ok(document.at_path(source.into_owned(), path.to_owned(), encoding));
        }
        Some((handle, original))
    } else {
        None
    };
    let parent = target
        .parent()
        .ok_or("The document has no parent folder.")?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = parent.join(format!(".sketio-{}-{stamp}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|error| error.to_string())?;
    let result = (|| -> io::Result<()> {
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        if let Some((mut existing, original)) = existing {
            verify_original(&mut existing, original)?;
            let backup = temp.with_extension("backup");
            // ReplaceFile transfers ACLs, creation time, encryption/compression
            // and named streams. A backup also covers its partial-failure cases.
            let replaced = unsafe {
                ReplaceFileW(
                    wide(&target).as_ptr(),
                    wide(&temp).as_ptr(),
                    wide(&backup).as_ptr(),
                    0,
                    ptr::null(),
                    ptr::null(),
                )
            };
            if replaced == 0 {
                let error = io::Error::last_os_error();
                if backup.exists() {
                    if !target.exists()
                        && unsafe { MoveFileExW(wide(&backup).as_ptr(), wide(&target).as_ptr(), 0) }
                            != 0
                    {
                        return Err(error);
                    }
                    return Err(io::Error::other(format!(
                        "{error}. Original file retained at {}",
                        backup.display()
                    )));
                }
                return Err(error);
            }
            drop(existing);
            let _ = fs::remove_file(backup);
            Ok(())
        } else {
            // Move without MOVEFILE_REPLACE_EXISTING if the destination did not exist.
            let temp = wide(&temp);
            let path = wide(path);
            if unsafe { MoveFileExW(temp.as_ptr(), path.as_ptr(), 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temp);
        return Err(error.to_string());
    }
    Ok(document.at_path(source.into_owned(), path.to_path_buf(), encoding))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_encoding_is_byte_identical_to_reference() {
        for source in [
            "",
            "ASCII only\n",
            "текст 🦀\r\n𐀀",
            "\0é",
            &"long ascii line\r\n".repeat(10_000),
        ] {
            let expected_le: Vec<_> = [0xff, 0xfe]
                .into_iter()
                .chain(source.encode_utf16().flat_map(u16::to_le_bytes))
                .collect();
            let expected_be: Vec<_> = [0xfe, 0xff]
                .into_iter()
                .chain(source.encode_utf16().flat_map(u16::to_be_bytes))
                .collect();
            let expected_bom: Vec<_> = [0xef, 0xbb, 0xbf]
                .into_iter()
                .chain(source.bytes())
                .collect();
            assert_eq!(encode(source, "UTF-16 LE").as_ref(), expected_le);
            assert_eq!(encode(source, "UTF-16 BE").as_ref(), expected_be);
            assert_eq!(encode(source, "UTF-8 BOM").as_ref(), expected_bom);
        }
    }

    #[test]
    fn unchanged_mixed_newlines_match_full_diff() {
        for original in [
            "a\rb\r\nc\n",
            "\r\n\r\n\n\r",
            "🦀\n🦀\r🦀\r\nlast",
            "same\rsame\nsame",
        ] {
            let text = normalized(original);
            assert!(matches_normalized(original, &text));
            assert_eq!(restore_endings(original, &text), original);
        }
    }

    #[test]
    fn save_preserves_utf16_bom_and_existing_mixed_line_endings() {
        let original = "a\r\nb\rc\n";
        assert_eq!(normalized(original), "a\nb\nc\n");
        for text in ["", "a", "\r", "\n\n\r\n\r", original, "🦀\r\n𐀀\r\r\n"] {
            let expected = normalized(text);
            assert!(matches_normalized(text, &expected));
            assert!(!matches_normalized(text, &format!("{expected}x")));
            assert!(!matches_normalized(text, &format!("x{expected}")));
        }
        assert_eq!(restore_endings(original, "a\nB\nc\n"), "a\r\nB\rc\n");
        assert_eq!(
            restore_endings(original, "a\nnew\nb\nc\n"),
            "a\r\nnew\r\nb\rc\n"
        );
        assert_eq!(
            restore_endings("a\r\nb\nc\rd\r\ne", "new\na\nb\nc\nd\neX"),
            "new\r\na\r\nb\nc\rd\r\neX"
        );
        assert_eq!(encode("Ж", "UTF-16 BE").as_ref(), [0xfe, 0xff, 0x04, 0x16]);
    }

    #[test]
    fn new_plain_formats_roundtrip_and_preserve_name() {
        let root = std::env::temp_dir().join(format!(
            "sketio-formats-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        struct Temp(std::path::PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = Temp(root);
        let source = Document::from_source("тест\r\n🦀\r\n".into(), None);
        for name in [
            "README",
            ".gitignore",
            "Audit.LOG",
            "a.ini",
            "build.cfg",
            "schema.json",
        ] {
            let path = root.0.join(name);
            let saved = save_as(&source, &path, "тест\n🦀\n").unwrap();
            assert_eq!(saved.path.as_ref(), Some(&path));
            assert_eq!(saved.source, source.source);
            assert_eq!(Document::open(&path).unwrap().source, source.source);
        }
        let path = root.0.join("binary.log");
        fs::write(&path, "binary\x03").unwrap();
        assert!(Document::open(&path).err().unwrap().contains("binary"));
        let bad = root.0.join("controls.cfg");
        assert!(save_as(&source, &bad, "binary\x03").is_err());
        assert!(!bad.exists());
    }

    #[test]
    fn explicit_encoding_preserves_bom_endings_and_stale_guard() {
        let root = std::env::temp_dir().join(format!(
            "sketio-encoding-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        struct Temp(std::path::PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = Temp(root);
        let source = "a\r\n🦀\r\n";
        let document = Document::from_source(source.into(), None);
        let normalized = normalized(source);
        for (i, encoding, expected) in [
            (
                0,
                SaveEncoding::Utf8,
                b"a\r\n\xf0\x9f\xa6\x80\r\n".as_slice(),
            ),
            (
                1,
                SaveEncoding::Utf8Bom,
                b"\xef\xbb\xbfa\r\n\xf0\x9f\xa6\x80\r\n".as_slice(),
            ),
            (
                2,
                SaveEncoding::Utf16Le,
                b"\xff\xfea\0\r\0\n\0\x3e\xd8\x80\xdd\r\0\n\0".as_slice(),
            ),
            (
                3,
                SaveEncoding::Utf16Be,
                b"\xfe\xff\0a\0\r\0\n\xd8\x3e\xdd\x80\0\r\0\n".as_slice(),
            ),
        ] {
            let path = root.0.join(format!("text-{i}.txt"));
            let saved = save_as_with_encoding(&document, &path, &normalized, encoding).unwrap();
            assert_eq!(saved.encoding, encoding.label());
            assert_eq!(fs::read(&path).unwrap(), expected);
            let opened = Document::open(&path).unwrap();
            assert_eq!(opened.source, source);
            assert_eq!(opened.encoding, encoding.label());
        }
        let path = root.0.join("existing.txt");
        fs::write(&path, b"original").unwrap();
        let original = Document::open(&path).unwrap();
        let converted =
            save_with_encoding(&original, &path, "original", SaveEncoding::Utf16Be).unwrap();
        assert_eq!(converted.encoding, "UTF-16 BE");
        assert_eq!(Document::open(&path).unwrap().source, "original");
        fs::write(&path, b"external").unwrap();
        assert!(
            save_as_with_encoding(&original, &path, "my edits", SaveEncoding::Utf16Le).is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), b"external");
    }

    #[test]
    fn large_plain_text_can_save_but_markdown_checks_encoded_bytes() {
        let directory = std::env::temp_dir().join(format!(
            "sketio-large-save-{}",
            crate::session::new_tab_id()
        ));
        fs::create_dir(&directory).unwrap();
        let plain = directory.join("large.txt");
        let markdown = directory.join("protected.md");
        fs::write(&markdown, b"keep this").unwrap();

        let mut document = Document::untitled(false);
        document.encoding = "UTF-16 LE";
        let text = "a".repeat(8 * 1024 * 1024);
        let error = save_as(&document, &markdown, &text).err().unwrap();
        assert!(error.contains("16 MiB"), "{error}");
        assert_eq!(fs::read(&markdown).unwrap(), b"keep this");

        let saved = save_as(&document, &plain, &text).unwrap();
        assert_eq!(saved.encoding, "UTF-16 LE");
        assert_eq!(fs::metadata(&plain).unwrap().len(), 16 * 1024 * 1024 + 2);
        let reopened = Document::open(&plain).unwrap();
        assert_eq!(reopened.encoding, saved.encoding);
        assert!(reopened.source == text);
        fs::remove_dir_all(directory).unwrap();
    }

    fn volume_capabilities(path: &Path) -> (String, u32) {
        use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;
        let file = File::open(path).unwrap();
        let mut flags = 0;
        let mut name = [0; 32];
        assert_ne!(
            unsafe {
                GetVolumeInformationByHandleW(
                    file.as_raw_handle(),
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut flags,
                    name.as_mut_ptr(),
                    name.len() as u32,
                )
            },
            0
        );
        let end = name.iter().position(|&unit| unit == 0).unwrap();
        (String::from_utf16(&name[..end]).unwrap(), flags)
    }

    /// Probe the volume independently of the Viewer save function. A broken
    /// production save must still fail the test on a working transactional volume.
    fn native_transacted_open(path: &Path) -> bool {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::{
            Foundation::{
                ERROR_CALL_NOT_IMPLEMENTED, ERROR_EFS_NOT_ALLOWED_IN_TRANSACTION,
                ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_RM_NOT_ACTIVE,
                ERROR_TRANSACTIONMANAGER_NOT_ONLINE, ERROR_TRANSACTIONS_UNSUPPORTED_REMOTE,
                GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
            },
            Storage::FileSystem::{
                CreateFileTransactedW, CreateTransaction, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING,
                RollbackTransaction,
            },
        };
        let unsupported = |error: io::Error| {
            assert!(
                matches!(
                    error.raw_os_error().map(|n| n as u32),
                    Some(
                        ERROR_CALL_NOT_IMPLEMENTED
                            | ERROR_EFS_NOT_ALLOWED_IN_TRANSACTION
                            | ERROR_INVALID_FUNCTION
                            | ERROR_NOT_SUPPORTED
                            | ERROR_RM_NOT_ACTIVE
                            | ERROR_TRANSACTIONMANAGER_NOT_ONLINE
                            | ERROR_TRANSACTIONS_UNSUPPORTED_REMOTE
                    )
                ),
                "unexpected error from native TxF capability probe: {error}"
            );
            false
        };
        let raw = unsafe {
            CreateTransaction(ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 5000, ptr::null())
        };
        if raw == INVALID_HANDLE_VALUE {
            return unsupported(io::Error::last_os_error());
        }
        let tx = unsafe { OwnedHandle::from_raw_handle(raw) };
        let file = unsafe {
            CreateFileTransactedW(
                wide(path).as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ,
                ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
                tx.as_raw_handle(),
                ptr::null(),
                ptr::null(),
            )
        };
        if file == INVALID_HANDLE_VALUE {
            return unsupported(io::Error::last_os_error());
        }
        drop(unsafe { File::from_raw_handle(file) });
        assert_ne!(unsafe { RollbackTransaction(tx.as_raw_handle()) }, 0);
        true
    }

    #[test]
    fn atomic_save_preserves_ntfs_streams_and_updates_every_hard_link() {
        let directory =
            std::env::temp_dir().join(format!("sketio-save-{}", crate::session::new_tab_id()));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("Camel.txt");
        let alias = directory.join("alias.txt");
        let stream = directory.join("Camel.txt:annotation");
        fs::write(&path, "original\r\n").unwrap();
        let (filesystem, flags) = volume_capabilities(&path);
        // FILE_NAMED_STREAMS and FILE_SUPPORTS_HARD_LINKS from the Windows SDK.
        let has_streams = flags & 0x0004_0000 != 0;
        if has_streams {
            fs::write(&stream, "metadata").unwrap();
        }
        let initial = Document::open(&path).unwrap();
        assert!(crate::same_file(&path, &directory.join("CAMEL.TXT")));
        let updated = save(&initial, &path, "updated\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"updated\r\n");
        if has_streams {
            assert_eq!(fs::read(&stream).unwrap(), b"metadata");
        }
        if flags & 0x0040_0000 == 0 {
            assert!(fs::hard_link(&path, &alias).is_err());
            fs::remove_dir_all(directory).unwrap();
            return;
        }
        fs::hard_link(&path, &alias).unwrap();
        assert!(crate::same_file(&path, &alias));
        let transacted = filesystem == "NTFS" && native_transacted_open(&path);
        let result = save(&updated, &path, "latest\n");
        if !transacted {
            assert!(result.err().unwrap().contains("Save As"));
            assert!(crate::same_file(&path, &alias));
            assert_eq!(fs::read(&path).unwrap(), b"updated\r\n");
            assert_eq!(fs::read(&alias).unwrap(), b"updated\r\n");
            if has_streams {
                assert_eq!(fs::read(&stream).unwrap(), b"metadata");
            }
            let copy = directory.join("copy.txt");
            save_as(&updated, &copy, "latest\n").unwrap();
            assert_eq!(fs::read(copy).unwrap(), b"latest\r\n");
            fs::remove_dir_all(directory).unwrap();
            return;
        }
        let saved = result.unwrap();
        assert_eq!(fs::read(&alias).unwrap(), b"latest\r\n");
        if has_streams {
            assert_eq!(fs::read(&stream).unwrap(), b"metadata");
        }
        assert!(crate::same_file(&path, &alias));
        assert!(
            save(&updated, &alias, "stale")
                .err()
                .unwrap()
                .contains("changed on disk")
        );
        save(&saved, &alias, "x").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"x");
        assert_eq!(fs::read(&alias).unwrap(), b"x");
        if has_streams {
            assert_eq!(fs::read(&stream).unwrap(), b"metadata");
        }
        let copy = directory.join("copy.txt");
        save_as(&updated, &copy, "latest\n").unwrap();
        assert_eq!(fs::read(copy).unwrap(), b"latest\r\n");
        fs::remove_dir_all(directory).unwrap();
    }
}
