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
    document::{Document, document_limit, read_limited, reserved_windows_name},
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

fn encode<'a>(source: &'a str, encoding: &str) -> Cow<'a, [u8]> {
    match encoding {
        "UTF-16 LE" => Cow::Owned(
            [0xff, 0xfe]
                .into_iter()
                .chain(source.encode_utf16().flat_map(u16::to_le_bytes))
                .collect(),
        ),
        "UTF-16 BE" => Cow::Owned(
            [0xfe, 0xff]
                .into_iter()
                .chain(source.encode_utf16().flat_map(u16::to_be_bytes))
                .collect(),
        ),
        "UTF-8 BOM" => Cow::Owned(
            [0xef, 0xbb, 0xbf]
                .into_iter()
                .chain(source.bytes())
                .collect(),
        ),
        _ => Cow::Borrowed(source.as_bytes()),
    }
}

pub fn save(document: &Document, path: &Path, text: &str) -> Result<Document, String> {
    let original = encode(&document.source, document.encoding);
    write(document, path, text, Some(original.as_ref()))
}

pub fn save_as(document: &Document, path: &Path, text: &str) -> Result<Document, String> {
    if path
        .file_name()
        .is_some_and(|name| reserved_windows_name(&name.to_string_lossy()))
    {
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
    write(document, path, text, original.as_deref())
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
) -> Result<Document, String> {
    let source = match document.line_endings {
        "Mixed" => restore_endings(&document.source, text),
        "LF" => text.to_owned(),
        "CR" => text.replace('\n', "\r"),
        _ => text.replace('\n', "\r\n"),
    };
    let bytes = encode(&source, document.encoding);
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
            return Ok(document.at_path(source, path.to_owned()));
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
    Ok(document.at_path(source, path.to_path_buf()))
}

#[cfg(test)]
mod tests {
    use super::*;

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
