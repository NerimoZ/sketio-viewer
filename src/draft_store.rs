//! Unsaved editing snapshots. A draft belongs to one window instance, not to
//! a shared session tab ID. The persisted original is never re-read from the
//! user's file, so recovery cannot turn an external edit into our save baseline.
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};

use crate::{
    document::{DOCUMENT_LIMIT, Document},
    rich_edit::wide,
    session,
};

const MAGIC: &[u8; 8] = b"SKDRAFT1";
const HEADER_LIMIT: usize = 512 * 1024;
// Windows edits are bounded in UTF-16 code units, not UTF-8 bytes. A BMP
// codepoint may require three UTF-8 bytes; astral codepoints use ≤2 per unit.
const TEXT_LIMIT: u64 = DOCUMENT_LIMIT * 3;

pub struct Draft {
    directory: PathBuf,
    id: String,
    lease: Option<File>,
    base: Option<Base>,
}

pub struct Recovered {
    pub session_id: String,
    pub document: Document,
    pub draft: Draft,
}

#[derive(Default)]
pub struct Recovery {
    pub drafts: Vec<Recovered>,
    pub errors: Vec<io::Error>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Base {
    path: Option<Vec<u16>>,
    untitled: Option<bool>,
    encoding: String,
    source_len: u64,
}

impl Base {
    fn new(document: &Document) -> Self {
        Self {
            path: document
                .path
                .as_deref()
                .map(|p| p.as_os_str().encode_wide().collect()),
            untitled: document.untitled,
            encoding: document.encoding.to_owned(),
            source_len: document.source.len() as u64,
        }
    }

    fn document(&self, source: String) -> io::Result<Document> {
        let path = self
            .path
            .as_deref()
            .map(|w| PathBuf::from(OsString::from_wide(w)));
        let mut document = Document::from_source(source, path);
        if document.path.is_none()
            && let Some(markdown) = self.untitled
        {
            document.title = Document::untitled(markdown).title;
        }
        document.untitled = self.untitled;
        document.encoding = match self.encoding.as_str() {
            "UTF-8" => "UTF-8",
            "UTF-8 BOM" => "UTF-8 BOM",
            "UTF-16 LE" => "UTF-16 LE",
            "UTF-16 BE" => "UTF-16 BE",
            _ => return Err(invalid("Unrecognized encoding in the saved draft.")),
        };
        if !document.can_edit() {
            return Err(invalid("The saved draft has no editable document."));
        }
        Ok(document)
    }
}

impl Draft {
    pub fn create(settings: &Path) -> io::Result<Self> {
        let directory = settings.join("drafts");
        fs::create_dir_all(&directory)?;
        // A recovered ID isn't assigned to another new tab. Independent
        // windows editing the same session tab will store separate copies.
        let id = session::new_tab_id();
        let lease = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(directory.join(format!("{id}.lock")))?;
        lease.lock()?;
        Ok(Self {
            directory,
            id,
            lease: Some(lease),
            base: None,
        })
    }

    pub fn checkpoint(
        &mut self,
        session_id: &str,
        document: &Document,
        text: &str,
    ) -> io::Result<()> {
        if !document.can_edit() || session_id.is_empty() || session_id.len() > 256 {
            return Err(invalid("The tab cannot be recorded for draft recovery."));
        }
        check_limit(text.len() as u64)?;
        if let Some(base) = &self.base {
            if base != &Base::new(document) {
                return Err(invalid("The document changed. Start a new draft record."));
            }
        } else {
            check_limit(document.source.len() as u64)?;
            let base = Base::new(document);
            let header = serde_json::to_vec(&base)?;
            if header.len() > HEADER_LIMIT {
                return Err(invalid("The draft's path metadata is too large."));
            }
            atomic_write(&self.path("base"), |file| {
                file.write_all(MAGIC)?;
                file.write_all(&(header.len() as u32).to_le_bytes())?;
                file.write_all(&header)?;
                file.write_all(document.source.as_bytes())
            })?;
            self.base = Some(base);
        }
        // Only the edited text is rewritten on later checkpoints. The two
        // files cannot disagree about the baseline, which is immutable until
        // discard. A crash before publishing a first snapshot leaves no entry.
        atomic_write(&self.path("draft"), |file| {
            file.write_all(MAGIC)?;
            file.write_all(&(session_id.len() as u32).to_le_bytes())?;
            file.write_all(session_id.as_bytes())?;
            file.write_all(text.as_bytes())
        })
    }

    /// Load the source and user edits only when the associated tab is activated.
    pub fn restore(&self) -> io::Result<(Document, String)> {
        let mut edited = File::open(self.path("draft"))?;
        let (header, bytes) = inspect_parts(&mut edited, 256)?;
        parse_session_id(header)?;
        let text = read_payload(edited, bytes)?;

        let mut original = File::open(self.path("base"))?;
        let (base, bytes) = inspect_base(&mut original)?;
        if self.base.as_ref() != Some(&base) {
            return Err(invalid("The draft's original metadata changed."));
        }
        let source = read_payload(original, bytes)?;
        Ok((base.document(source)?, text))
    }

    pub fn discard(&mut self) -> io::Result<()> {
        // This is the recovery transaction pointer. Remove it first; do not
        // delete its baseline while a recoverable record can still reference it.
        remove_if_present(&self.path("draft"))?;
        self.base = None;
        let _ = remove_if_present(&self.path("base"));
        Ok(())
    }

    fn path(&self, extension: &str) -> PathBuf {
        self.directory.join(format!("{}.{extension}", self.id))
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        // Keep a complete abandoned snapshot, releasing only its lease.
        if self
            .path("draft")
            .metadata()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            let _ = remove_if_present(&self.path("base"));
            drop(self.lease.take());
            // IDs are never reused; a stale scanner seeing this id cannot
            // restore anything since the .draft pointer no longer exists.
            let _ = remove_if_present(&self.path("lock"));
        }
    }
}

pub fn recover(settings: &Path) -> io::Result<Recovery> {
    let directory = settings.join("drafts");
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Recovery::default()),
        Err(e) => return Err(e),
    };
    let mut result = Recovery::default();
    let mut ids = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => {
                let name = entry.file_name();
                if let Some(stem) = name.to_str().and_then(|s| s.strip_suffix(".draft"))
                    && valid_id(stem)
                {
                    ids.push(stem.to_owned());
                }
            }
            Err(error) => result.errors.push(error),
        }
    }
    ids.sort_unstable();
    for id in ids {
        match claim(&directory, id.clone()) {
            Ok(Some(draft)) => result.drafts.push(draft),
            Ok(None) => {}
            Err(error) => result.errors.push(io::Error::new(
                error.kind(),
                format!("Could not restore a saved draft ({id}). {error}"),
            )),
        }
    }
    Ok(result)
}

fn claim(directory: &Path, id: String) -> io::Result<Option<Recovered>> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join(format!("{id}.lock")))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(None),
        Err(TryLockError::Error(error)) => return Err(error),
    }
    let mut draft = Draft {
        directory: directory.to_owned(),
        id,
        lease: Some(lock),
        base: None,
    };
    let mut edited = match File::open(draft.path("draft")) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let (session_id, _) = inspect_parts(&mut edited, 256)?;
    let session_id = parse_session_id(session_id)?;
    let (base, _) = inspect_base(&mut File::open(draft.path("base"))?)?;
    // This startup scan doesn't read either payload. The placeholder lets the
    // app recover the tab label/type immediately; Draft::restore owns lazy I/O.
    let document = base.document(String::new())?;
    draft.base = Some(base);
    Ok(Some(Recovered {
        session_id,
        document,
        draft,
    }))
}

fn parse_session_id(header: Vec<u8>) -> io::Result<String> {
    let id = String::from_utf8(header).map_err(|_| invalid("Invalid draft tab ID."))?;
    if id.is_empty() {
        return Err(invalid("Empty draft tab ID."));
    }
    Ok(id)
}

fn inspect_base(file: &mut File) -> io::Result<(Base, u64)> {
    let (header, bytes) = inspect_parts(file, HEADER_LIMIT)?;
    let base: Base = serde_json::from_slice(&header)?;
    if base.source_len != bytes {
        return Err(invalid("The draft's original text is incomplete."));
    }
    Ok((base, bytes))
}

fn inspect_parts(file: &mut File, header_limit: usize) -> io::Result<(Vec<u8>, u64)> {
    let mut marker = [0; 8];
    let mut length = [0; 4];
    file.read_exact(&mut marker)?;
    file.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if &marker != MAGIC || length > header_limit {
        return Err(invalid("Invalid saved draft header."));
    }
    let bytes = file
        .metadata()?
        .len()
        .checked_sub((marker.len() + 4 + length) as u64)
        .ok_or_else(|| invalid("The saved draft is incomplete."))?;
    check_limit(bytes)?;
    let mut header = vec![0; length];
    file.read_exact(&mut header)?;
    Ok((header, bytes))
}

fn read_payload(file: File, bytes: u64) -> io::Result<String> {
    let mut text = String::with_capacity(bytes as usize);
    file.take(bytes + 1).read_to_string(&mut text)?;
    if text.len() as u64 != bytes {
        return Err(invalid("The saved draft changed while it was read."));
    }
    Ok(text)
}

fn atomic_write(
    destination: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let temp = destination.with_extension(format!("{}.tmp", session::new_tab_id()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)?;
    let written = write(&mut file).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| {
        let from = wide(&temp);
        let to = wide(destination);
        let ok = unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    });
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn valid_id(id: &str) -> bool {
    id.len() <= 80 && {
        let mut parts = id.split('-');
        (0..3).all(|_| {
            parts
                .next()
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        }) && parts.next().is_none()
    }
}

fn check_limit(bytes: u64) -> io::Result<()> {
    if bytes > TEXT_LIMIT {
        Err(invalid("The draft exceeds the recovery size limit."))
    } else {
        Ok(())
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory() -> PathBuf {
        std::env::temp_dir().join(format!("sketio-draft-test-{}", session::new_tab_id()))
    }

    #[test]
    fn recovers_full_draft_and_original_without_overwriting_changed_file() {
        let settings = directory();
        fs::create_dir_all(&settings).unwrap();
        let file = settings.join("test.txt");
        let baseline = "Оригинал 🦀\r\nLast line\rMixed\n";
        let bytes = [0xfe, 0xff]
            .into_iter()
            .chain(baseline.encode_utf16().flat_map(u16::to_be_bytes))
            .collect::<Vec<_>>();
        fs::write(&file, bytes).unwrap();
        let document = Document::open(&file).unwrap();
        let old = "changed";
        let new = "🦀 Выживает\nмного строк\nآخر";
        let mut draft = Draft::create(&settings).unwrap();
        draft.checkpoint("tab-one", &document, old).unwrap();
        let previous_original = fs::read(draft.path("base")).unwrap();
        draft.checkpoint("tab-one", &document, new).unwrap();
        assert_eq!(fs::read(draft.path("base")).unwrap(), previous_original);
        fs::write(&file, b"external edit").unwrap();
        assert!(recover(&settings).unwrap().drafts.is_empty());
        drop(draft);

        let mut recovery = recover(&settings).unwrap();
        assert!(recovery.errors.is_empty());
        let mut item = recovery.drafts.pop().unwrap();
        assert_eq!(item.session_id, "tab-one");
        assert_eq!(item.document.encoding, "UTF-16 BE");
        assert!(
            item.document.source.is_empty(),
            "scan must not load the payload"
        );
        let (restored, text) = item.draft.restore().unwrap();
        assert_eq!(restored.line_endings, "Mixed");
        assert_eq!(restored.source, baseline);
        assert_eq!(text, new);
        assert_eq!(fs::read(&file).unwrap(), b"external edit");
        let error = crate::file_edit::save(&restored, &file, &text)
            .err()
            .unwrap();
        assert!(error.contains("changed on disk"), "{error}");
        assert_eq!(fs::read(&file).unwrap(), b"external edit");
        item.draft.discard().unwrap();
        drop(item);
        assert!(recover(&settings).unwrap().drafts.is_empty());
        fs::remove_dir_all(settings).unwrap();
    }

    #[test]
    fn abandoned_forks_stay_isolated_from_active_and_discarded_copies() {
        let settings = directory();
        let doc = Document::untitled(false);
        let mut a = Draft::create(&settings).unwrap();
        let mut b = Draft::create(&settings).unwrap();
        let mut c = Draft::create(&settings).unwrap();
        for (draft, text) in [(&mut a, "a"), (&mut b, "b"), (&mut c, "c")] {
            draft
                .checkpoint("same-shared-session-tab", &doc, text)
                .unwrap();
        }
        a.discard().unwrap();
        drop(a);
        drop(b);
        let recovery = recover(&settings).unwrap();
        assert!(recovery.errors.is_empty());
        assert_eq!(recovery.drafts.len(), 1);
        assert_eq!(recovery.drafts[0].draft.restore().unwrap().1, "b");
        assert_eq!(recovery.drafts[0].document.title, "Untitled.txt");
        assert!(recover(&settings).unwrap().drafts.is_empty());
        drop(recovery);
        drop(c);
        let mut texts: Vec<_> = recover(&settings)
            .unwrap()
            .drafts
            .into_iter()
            .map(|item| item.draft.restore().unwrap().1)
            .collect();
        texts.sort_unstable();
        assert_eq!(texts, ["b", "c"]);
        fs::remove_dir_all(settings).unwrap();
    }

    #[test]
    fn startup_claim_reads_only_metadata_and_corrupt_payload_is_kept() {
        use io::{Seek, SeekFrom};

        let settings = directory();
        let doc = Document::untitled(true);
        let mut draft = Draft::create(&settings).unwrap();
        draft
            .checkpoint("tab-one", &doc, "loaded on activation")
            .unwrap();
        let snapshot = draft.path("draft");
        drop(draft);

        let mut file = OpenOptions::new().write(true).open(&snapshot).unwrap();
        file.seek(SeekFrom::End(-1)).unwrap();
        file.write_all(&[0xff]).unwrap();
        drop(file);

        let result = recover(&settings).unwrap();
        assert!(
            result.errors.is_empty(),
            "header scan must not read the edited text"
        );
        assert_eq!(result.drafts.len(), 1);
        assert!(result.drafts[0].document.source.is_empty());
        assert_eq!(
            result.drafts[0].draft.restore().err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );
        drop(result);
        assert!(
            snapshot.exists(),
            "failed restore must not discard the only copy"
        );
        fs::remove_dir_all(settings).unwrap();
    }

    #[test]
    fn failed_checkpoint_does_not_replace_the_last_complete_copy() {
        let settings = directory();
        let doc = Document::untitled(false);
        let mut draft = Draft::create(&settings).unwrap();
        draft
            .checkpoint("tab-one", &doc, "previous complete copy")
            .unwrap();
        let snapshot = draft.path("draft");
        assert!(
            atomic_write(&snapshot, |file| {
                file.write_all(b"a partially written replacement")?;
                Err(io::Error::other("simulated write failure"))
            })
            .is_err()
        );
        assert_eq!(fs::read_dir(settings.join("drafts")).unwrap().count(), 3);
        drop(draft);
        let result = recover(&settings).unwrap();
        assert!(result.errors.is_empty());
        assert_eq!(
            result.drafts[0].draft.restore().unwrap().1,
            "previous complete copy"
        );
        drop(result);
        fs::remove_dir_all(settings).unwrap();
    }

    #[test]
    fn broken_or_oversized_snapshot_does_not_hide_valid_recovery() {
        let settings = directory();
        let doc = Document::untitled(true);
        let mut complete = Draft::create(&settings).unwrap();
        complete
            .checkpoint("complete", &doc, "keep UTF-8 🌿")
            .unwrap();
        let broken = Draft::create(&settings).unwrap();
        let mut file = File::create(broken.path("draft")).unwrap();
        file.write_all(MAGIC).unwrap();
        file.write_all(&1u32.to_le_bytes()).unwrap();
        file.write_all(b"b").unwrap();
        file.set_len(13 + TEXT_LIMIT + 1).unwrap();
        drop(file);
        let broken_path = broken.path("draft");
        drop(broken);
        drop(complete);
        let recovery = recover(&settings).unwrap();
        assert_eq!(recovery.errors.len(), 1);
        assert_eq!(recovery.drafts.len(), 1);
        assert_eq!(
            recovery.drafts[0].draft.restore().unwrap().1,
            "keep UTF-8 🌿"
        );
        assert!(broken_path.exists());
        drop(recovery);
        fs::remove_dir_all(settings).unwrap();
    }
}
