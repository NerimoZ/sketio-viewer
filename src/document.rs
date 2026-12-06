use std::{
    fmt::Write as _,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

use html5gum::{DefaultEmitter, Token, Tokenizer};
use percent_encoding::percent_decode_str;
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, html};

mod text_stats;
use text_stats::TextStats;

pub const DOCUMENT_LIMIT: u64 = 64 * 1024 * 1024;
pub(crate) const MARKDOWN_DOCUMENT_LIMIT: u64 = 16 * 1024 * 1024;

pub fn document_limit(path: &Path) -> u64 {
    if is_markdown(path) {
        MARKDOWN_DOCUMENT_LIMIT
    } else {
        DOCUMENT_LIMIT
    }
}

const IMAGE_LIMIT: u64 = 32 * 1024 * 1024;
const WELCOME: &str = include_str!("../ui/welcome.md");

pub struct Document {
    pub title: String,
    pub char_count: usize,
    pub editor_char_count: usize,
    pub line_endings: &'static str,
    pub encoding: &'static str,
    pub path: Option<PathBuf>,
    pub untitled: Option<bool>,
    pub source: String,
}

impl Document {
    pub fn welcome() -> Self {
        Self::from_source(WELCOME.into(), None)
    }

    pub fn absolute_path(path: &Path) -> Result<PathBuf, String> {
        if !is_supported(path) {
            return Err("Choose a text file (.txt, .md, .markdown, .log, .ini, .cfg, .json, or no extension).".into());
        }
        std::path::absolute(path).map_err(|error| error.to_string())
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let path = Self::absolute_path(path)?;
        let bytes = read_limited(&path, document_limit(&path))
            .map_err(|error| format!("Could not read the document. {error}"))?;
        let (content, encoding, stats) = decode_and_scan(bytes)?;
        if stats.has_nul || !validates_new_text_format(&path, &content) {
            return Err("This file contains binary data.".into());
        }
        Ok(Self::with_stats(content, Some(path), encoding, stats))
    }

    pub fn from_source(source: String, path: Option<PathBuf>) -> Self {
        let stats = text_stats::scan(source.as_bytes());
        Self::with_stats(source, path, "UTF-8", stats)
    }

    fn with_stats(
        source: String,
        path: Option<PathBuf>,
        encoding: &'static str,
        stats: TextStats,
    ) -> Self {
        Self {
            title: path
                .as_deref()
                .and_then(Path::file_name)
                .map_or_else(|| "Start here".into(), |name| name.to_string_lossy().into()),
            char_count: stats.chars,
            editor_char_count: stats.chars - stats.crlf,
            line_endings: stats.endings(),
            encoding,
            path,
            untitled: None,
            source,
        }
    }

    pub fn is_markdown(&self) -> bool {
        self.untitled
            .unwrap_or_else(|| self.path.as_deref().is_none_or(is_markdown))
    }

    pub fn untitled(markdown: bool) -> Self {
        let mut document = Self::from_source(String::new(), None);
        document.untitled = Some(markdown);
        document.title = if markdown {
            "Untitled.md"
        } else {
            "Untitled.txt"
        }
        .into();
        document
    }

    pub fn can_edit(&self) -> bool {
        self.path.is_some() || self.untitled.is_some()
    }

    pub fn at_path(&self, source: String, path: PathBuf, encoding: &'static str) -> Self {
        let mut document = Self::from_source(source, Some(path));
        document.encoding = encoding;
        document
    }
}

pub struct ReadingHtml<'a> {
    pub html: String,
    pub links: Vec<String>,
    images: Vec<PathBuf>,
    path: Option<&'a Path>,
}

impl<'a> ReadingHtml<'a> {
    pub fn new(document: &'a Document, source: &str) -> Self {
        let mut doc = Self {
            html: String::new(),
            links: Vec::new(),
            images: Vec::new(),
            path: document.path.as_deref(),
        };
        if !document.is_markdown() {
            doc.html.push_str("<pre>");
            escape_text(&mut doc.html, source);
            doc.html.push_str("</pre>");
            return doc;
        }
        let options = Options::ENABLE_TABLES
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_GFM;
        let mut output = String::with_capacity(source.len());
        let mut events = Parser::new_ext(source, options).peekable();
        let sanitized = std::iter::from_fn(|| {
            let event = events.next()?;
            // A block may contain tags whose attributes span several Markdown lines.
            if let Event::Html(raw) = event {
                let mut source = std::borrow::Cow::Borrowed(raw.as_ref());
                while let Some(Event::Html(next)) =
                    events.next_if(|event| matches!(event, Event::Html(_)))
                {
                    source.to_mut().push_str(&next);
                }
                return Some(Event::Html(doc.static_html(&source).into()));
            }
            Some(doc.event(event))
        });
        html::push_html(&mut output, sanitized);
        doc.html = output;
        doc
    }

    fn event<'source>(&mut self, event: Event<'source>) -> Event<'source> {
        match event {
            Event::InlineHtml(source) => Event::InlineHtml(self.static_html(&source).into()),
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let dest_url = CowStr::from(self.link_token(dest_url.into_string()));
                Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    title,
                    id,
                })
            }
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let dest_url = self.image_token(&dest_url);
                Event::Start(Tag::Image {
                    link_type,
                    dest_url: dest_url.into(),
                    title,
                    id,
                })
            }
            event => event,
        }
    }

    fn link_token(&mut self, url: String) -> String {
        let index = self.links.len();
        self.links.push(url);
        format!("#sketio-link-{index}")
    }

    fn image_token(&mut self, url: &str) -> String {
        let source = self
            .path
            .and_then(Path::parent)
            .and_then(|parent| relative_path(parent, url));
        let Some(path) = source.filter(|path| image_mime(path).is_some()) else {
            return "/image/unavailable".into();
        };
        let index = self.images.len();
        self.images.push(path);
        format!("/image/{index}")
    }

    fn static_html(&mut self, source: &str) -> String {
        let mut output = String::with_capacity(source.len());
        let mut emitter = DefaultEmitter::<()>::default();
        emitter.naively_switch_states(true);

        // Rebuild the markup. Untrusted strings can only reach the output as text
        // or escaped attributes, and navigation always goes through the Rust host.
        for token in Tokenizer::new_with_emitter(source, emitter).flatten() {
            match token {
                Token::StartTag(tag) => {
                    let name = String::from_utf8_lossy(&tag.name);
                    if !static_element(&name) && !matches!(name.as_ref(), "br" | "hr" | "img") {
                        output.push_str("&lt;");
                        escape_text(&mut output, &name);
                        output.push_str("&gt;");
                        continue;
                    }
                    output.push('<');
                    output.push_str(&name);
                    let attr = |key: &[u8]| {
                        tag.attributes
                            .get(key)
                            .and_then(|item| std::str::from_utf8(&item.value).ok())
                    };
                    if let Some(title) = attr(b"title") {
                        write_attribute(&mut output, "title", title);
                    }
                    if let Some(id) = attr(b"id") {
                        write_attribute(&mut output, "id", id);
                    }
                    match name.as_ref() {
                        "a" => {
                            if let Some(name) = attr(b"name") {
                                write_attribute(&mut output, "name", name);
                            }
                            if let Some(href) = attr(b"href") {
                                write_attribute(&mut output, "href", &self.link_token(href.into()));
                            }
                        }
                        "img" => {
                            if let Some(src) = attr(b"src") {
                                write_attribute(&mut output, "src", &self.image_token(src));
                            }
                            if let Some(alt) = attr(b"alt") {
                                write_attribute(&mut output, "alt", alt);
                            }
                            for dimension in ["width", "height"] {
                                if let Some(value) = attr(dimension.as_bytes())
                                    .and_then(|value| value.parse::<u16>().ok())
                                    .filter(|value| *value > 0 && *value <= 16_384)
                                {
                                    let _ = write!(output, " {dimension}=\"{value}\"");
                                }
                            }
                        }
                        "p" | "div" | "td" | "th" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                            if let Some(align @ ("left" | "center" | "right")) = attr(b"align") {
                                write_attribute(&mut output, "align", align);
                            }
                        }
                        "details" if tag.attributes.contains_key(b"open".as_slice()) => {
                            output.push_str(" open");
                        }
                        _ => {}
                    }
                    output.push('>');
                }
                Token::EndTag(tag) => {
                    let name = String::from_utf8_lossy(&tag.name);
                    if static_element(&name) {
                        output.push_str("</");
                        output.push_str(&name);
                        output.push('>');
                    } else if !matches!(name.as_ref(), "br" | "hr" | "img") {
                        output.push_str("&lt;/");
                        escape_text(&mut output, &name);
                        output.push_str("&gt;");
                    }
                }
                Token::String(text) => {
                    escape_text(&mut output, &String::from_utf8_lossy(&text.value))
                }
                Token::Comment(_) | Token::Doctype(_) | Token::Error(_) => {}
            }
        }
        output
    }

    pub fn image(&self, key: &str) -> Option<(&'static str, Vec<u8>)> {
        let path = self.images.get(key.parse::<usize>().ok()?)?;
        Some((image_mime(path)?, read_limited(path, IMAGE_LIMIT).ok()?))
    }
}

fn static_element(name: &str) -> bool {
    matches!(
        name,
        "a" | "b"
            | "blockquote"
            | "caption"
            | "code"
            | "dd"
            | "del"
            | "details"
            | "div"
            | "dl"
            | "dt"
            | "em"
            | "figcaption"
            | "figure"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "i"
            | "ins"
            | "kbd"
            | "li"
            | "mark"
            | "ol"
            | "p"
            | "pre"
            | "s"
            | "samp"
            | "small"
            | "span"
            | "strong"
            | "sub"
            | "summary"
            | "sup"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "u"
            | "ul"
    )
}

fn write_attribute(output: &mut String, name: &str, value: &str) {
    let _ = write!(output, " {name}=\"");
    escape_text(output, value);
    output.push('"');
}

fn escape_text(output: &mut String, value: &str) {
    let mut last = 0;
    for (index, byte) in value.bytes().enumerate() {
        let replacement = match byte {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            _ => continue,
        };
        output.push_str(&value[last..index]);
        output.push_str(replacement);
        last = index + 1;
    }
    output.push_str(&value[last..]);
}

pub fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown")
        })
}

fn is_editor_extension(path: &Path) -> bool {
    is_markdown(path)
        || path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
}

pub fn is_supported(path: &Path) -> bool {
    path.file_name().is_some()
        && !unsafe_windows_path(path)
        && (is_editor_extension(path)
            || path.extension().is_none_or(|ext| {
                ["log", "ini", "cfg", "json"]
                    .iter()
                    .any(|allowed| ext.eq_ignore_ascii_case(allowed))
            }))
}

pub(crate) fn validates_new_text_format(path: &Path, text: &str) -> bool {
    is_editor_extension(path) || !has_binary_controls(text)
}

fn has_binary_controls(text: &str) -> bool {
    let bad = |b| matches!(b, 0..=8 | 11 | 14..=31 | 127);
    let bytes = text.as_bytes();
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::*;
        let (blocks, tail) = bytes.as_chunks::<16>();
        // SAFETY: SSE2 is always available on x86-64, and each load reads
        // exactly one complete block. Non-ASCII UTF-8 bytes compare as negative.
        unsafe {
            let mask = _mm_set1_epi8(32);
            for b in blocks {
                let v = _mm_loadu_si128(b.as_ptr().cast());
                let c0 = _mm_and_si128(
                    _mm_cmpgt_epi8(mask, v),
                    _mm_cmpgt_epi8(v, _mm_set1_epi8(-1)),
                );
                let allowed = _mm_or_si128(
                    _mm_or_si128(
                        _mm_cmpeq_epi8(v, _mm_set1_epi8(9)),
                        _mm_cmpeq_epi8(v, _mm_set1_epi8(10)),
                    ),
                    _mm_or_si128(
                        _mm_cmpeq_epi8(v, _mm_set1_epi8(12)),
                        _mm_cmpeq_epi8(v, _mm_set1_epi8(13)),
                    ),
                );
                let invalid = _mm_or_si128(
                    _mm_andnot_si128(allowed, c0),
                    _mm_cmpeq_epi8(v, _mm_set1_epi8(127)),
                );
                if _mm_movemask_epi8(invalid) != 0 {
                    return true;
                }
            }
        }
        tail.iter().copied().any(bad)
    }
    #[cfg(not(target_arch = "x86_64"))]
    bytes.iter().copied().any(bad)
}

pub fn relative_path(parent: &Path, url: &str) -> Option<PathBuf> {
    let url = url.split(['#', '?']).next()?;
    let decoded = percent_decode_str(url).decode_utf8().ok()?;
    if decoded.is_empty()
        || decoded.starts_with(['/', '\\'])
        || decoded.contains(':')
        || decoded.chars().any(char::is_control)
    {
        return None;
    }
    Some(parent.join(decoded.as_ref()))
}

pub fn reserved_windows_name(name: &str) -> bool {
    let basename = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let name = basename.to_ascii_uppercase();
    if matches!(
        name.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    name.strip_prefix("COM")
        .or_else(|| name.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

pub(crate) fn unsafe_windows_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    path.components().any(|part| match part {
        Component::Normal(name) => {
            let name = name.to_string_lossy();
            reserved_windows_name(&name) || name.contains(':') || name.ends_with(['.', ' '])
        }
        Component::Prefix(prefix) => {
            matches!(prefix.kind(), Prefix::DeviceNS(_) | Prefix::Verbatim(_))
        }
        _ => false,
    })
}

pub(crate) fn read_limited(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    if unsafe_windows_path(path) {
        return Err(io::Error::other(
            "Windows device names and unsafe paths cannot be opened.",
        ));
    }
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("The path does not point to a file."));
    }
    let size = metadata.len();
    if size > limit {
        return Err(io::Error::other(format!(
            "File exceeds {} MiB.",
            limit / 1024 / 1024
        )));
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("File grew beyond the size limit."));
    }
    Ok(bytes)
}

/// Fast, bounded conversion for ASCII-only UTF-16 logs. Before packing the
/// low byte of each word, prove that all discarded bytes and high bits are zero.
fn ascii_utf16(body: &[u8], little: bool) -> Option<String> {
    if body.len() < 256 {
        return None;
    }
    let mask = if little {
        0xff80_ff80_ff80_ff80
    } else {
        0x80ff_80ff_80ff_80ff
    };
    let (words, rest) = body.as_chunks::<8>();
    if words.iter().any(|w| u64::from_le_bytes(*w) & mask != 0)
        || rest
            .as_chunks::<2>()
            .0
            .iter()
            .any(|p| u16::from_le_bytes(*p) & mask as u16 != 0)
    {
        return None;
    }
    let mut ascii = Vec::with_capacity(body.len() / 2);
    #[cfg(target_arch = "x86_64")]
    let tail = {
        use std::arch::x86_64::*;
        let (chunks, tail) = body.as_chunks::<32>();
        for c in chunks {
            // SAFETY: the two unaligned 16-byte reads cover this full
            // 32-byte array; transmuting the packed vector preserves its bytes.
            let packed: [u8; 16] = unsafe {
                let first = _mm_loadu_si128(c.as_ptr().cast());
                let last = _mm_loadu_si128(c.as_ptr().add(16).cast());
                let v = if little {
                    _mm_packus_epi16(first, last)
                } else {
                    _mm_packus_epi16(_mm_srli_epi16(first, 8), _mm_srli_epi16(last, 8))
                };
                std::mem::transmute(v)
            };
            ascii.extend_from_slice(&packed);
        }
        tail
    };
    #[cfg(not(target_arch = "x86_64"))]
    let tail = body;
    let offset = usize::from(!little);
    ascii.extend(tail.as_chunks::<2>().0.iter().map(|p| p[offset]));
    // SAFETY: every input word was checked to be ASCII.
    Some(unsafe { String::from_utf8_unchecked(ascii) })
}

fn decode_and_scan(mut bytes: Vec<u8>) -> Result<(String, &'static str, TextStats), String> {
    let invalid_encoding = || "Save this document as UTF-8 or UTF-16 and try again.".to_owned();
    if let [0xff, 0xfe, body @ ..] | [0xfe, 0xff, body @ ..] = bytes.as_slice() {
        if body.len() % 2 != 0 {
            return Err(invalid_encoding());
        }
        let (to_word, encoding) = if bytes[0] == 0xff {
            (u16::from_le_bytes as fn(_) -> _, "UTF-16 LE")
        } else {
            (u16::from_be_bytes as fn(_) -> _, "UTF-16 BE")
        };
        let content = if let Some(content) = ascii_utf16(body, bytes[0] == 0xff) {
            content
        } else {
            let words = body.as_chunks::<2>().0.iter().copied().map(to_word);
            let mut content = String::with_capacity(body.len() / 2);
            for character in char::decode_utf16(words) {
                content.push(character.map_err(|_| invalid_encoding())?);
            }
            content
        };
        let stats = text_stats::scan(content.as_bytes());
        return Ok((content, encoding, stats));
    }
    let encoding = if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        bytes.copy_within(3.., 0);
        bytes.truncate(bytes.len() - 3);
        "UTF-8 BOM"
    } else {
        "UTF-8"
    };
    let stats = text_stats::scan(&bytes);
    let content = if stats.non_ascii {
        String::from_utf8(bytes).map_err(|_| invalid_encoding())?
    } else {
        // SAFETY: scan examined every byte and found no high bit; ASCII is UTF-8.
        unsafe { String::from_utf8_unchecked(bytes) }
    };
    Ok((content, encoding, stats))
}

#[cfg(test)]
fn decode(bytes: Vec<u8>) -> Result<(String, &'static str), String> {
    decode_and_scan(bytes).map(|(content, encoding, _)| (content, encoding))
}

fn image_mime(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpeg" | "jpg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "svg" => Some("image/svg+xml"),
        "avif" => Some("image/avif"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_match_scalar_reference_at_vector_and_utf8_boundaries() {
        for pad in 0..35 {
            for newline in ["", "\r", "\n", "\r\n", "\r\r\n", "\r\n\n", "\r\n\r"] {
                for text in ["", "a", "🚀", "é中", "\0"] {
                    let source = format!("{}{newline}{text}{newline}{text}", "x".repeat(pad));
                    let stats = text_stats::scan(source.as_bytes());
                    let crlf = source.matches("\r\n").count();
                    let bare_lf = source.matches('\n').count() != crlf;
                    let bare_cr = source.matches('\r').count() != crlf;
                    let ending = match (crlf != 0, bare_lf, bare_cr) {
                        (true, false, false) => "CRLF",
                        (false, true, false) => "LF",
                        (false, false, true) => "CR",
                        (false, false, false) => "",
                        _ => "Mixed",
                    };
                    assert_eq!(stats.chars, source.chars().count());
                    assert_eq!(stats.crlf, crlf);
                    assert_eq!(stats.endings(), ending);
                    assert_eq!(stats.has_nul, source.contains('\0'));
                    assert_eq!(stats.non_ascii, !source.is_ascii());
                }
            }
        }
    }

    #[test]
    fn invalid_utf8_is_rejected_at_block_boundaries() {
        for len in [1, 15, 16, 17, 255 * 16, 255 * 16 + 1, 8193] {
            for index in [0, len / 2, len - 1] {
                let mut bytes = vec![b'x'; len];
                bytes[index] = 0xff;
                assert!(decode(bytes).is_err());
            }
        }
    }

    #[test]
    fn counts_all_matches_across_simd_reduction_groups() {
        let source = "\r\n🤍é".repeat(4_097);
        let stats = text_stats::scan(source.as_bytes());
        assert_eq!(stats.chars, 4 * 4_097);
        assert_eq!(stats.crlf, 4_097);
        assert_eq!(stats.endings(), "CRLF");
        assert!(!stats.has_nul);
        assert!(stats.non_ascii);
    }

    #[test]
    fn larger_plain_files_open_without_relaxing_markdown_limit() {
        use std::{
            fs,
            time::{SystemTime, UNIX_EPOCH},
        };

        let dir = std::env::temp_dir().join(format!(
            "sketio-open-limit-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        let txt = dir.join("large.txt");
        let md = dir.join("large.Markdown");
        let bytes = MARKDOWN_DOCUMENT_LIMIT as usize + 1;
        assert_eq!(document_limit(&txt), 64 * 1024 * 1024);
        assert_eq!(document_limit(&md), 16 * 1024 * 1024);
        fs::write(&txt, vec![b'x'; bytes]).unwrap();
        let doc = Document::open(&txt).unwrap();
        assert_eq!(doc.char_count, bytes);
        assert_eq!(doc.source.len(), bytes);
        assert_eq!(doc.source.as_bytes().last(), Some(&b'x'));
        drop(doc);
        fs::rename(&txt, &md).unwrap();
        assert!(Document::open(&md).err().unwrap().contains("16 MiB"));
        fs::rename(&md, &txt).unwrap();
        File::options()
            .write(true)
            .open(&txt)
            .unwrap()
            .set_len(DOCUMENT_LIMIT + 1)
            .unwrap();
        assert!(Document::open(&txt).err().unwrap().contains("64 MiB"));
    }

    #[test]
    fn renders_tables_tasks_code_and_footnotes() {
        let markdown = "# Hello\n\n| A |\n| - |\n| B |\n\n- [x] Done\n\n```rust\nlet x = 1;\n```\n\nA note.[^1]\n\n[^1]: Text";
        let source = Document::from_source(markdown.into(), None);
        let document = ReadingHtml::new(&source, markdown);
        for element in [
            "<h1>",
            "<table>",
            "type=\"checkbox\"",
            "language-rust",
            "footnote-definition",
        ] {
            assert!(document.html.contains(element), "missing {element}");
        }
    }

    #[test]
    fn escapes_html_and_keeps_urls_out_of_active_attributes() {
        let markdown = "<script>alert(1)</script>\n\n[link](javascript:alert%281%29)\n\n![remote](https://example.com/a.png)";
        let source = Document::from_source(markdown.into(), Some("folder/doc.md".into()));
        let document = ReadingHtml::new(&source, markdown);
        assert!(document.html.contains("&lt;script&gt;"));
        assert!(document.html.contains("href=\"#sketio-link-0\""));
        assert!(!document.html.contains("https://example.com"));
        assert!(!document.html.contains("javascript:"));
    }

    #[test]
    fn renders_static_readme_html_and_rewrites_links() {
        let markdown = r##"<p align="center" style="position:fixed">
<img
  src="brand%20mark.png" width="900" alt="Sketio! &amp; friends" onerror="run()">
<a href="guide.md#start" onclick="run()">Guide</a>
</p>

<details open><summary>More</summary>

Press <kbd>Ctrl</kbd>.

</details>"##;
        let source = Document::from_source(markdown.into(), Some("folder/doc.md".into()));
        let document = ReadingHtml::new(&source, markdown);
        assert!(document.html.contains(r#"<p align="center">"#));
        assert!(document.html.contains(r#"src="/image/0""#));
        assert!(document.html.contains(r#"width="900""#));
        assert!(document.html.contains(r#"alt="Sketio! &amp; friends""#));
        assert!(
            document
                .html
                .contains(r##"<a href="#sketio-link-0">Guide</a>"##)
        );
        assert!(
            document
                .html
                .contains("<details open><summary>More</summary>")
        );
        assert!(document.html.contains("<kbd>Ctrl</kbd>"));
        for forbidden in ["onerror", "onclick", "position:fixed"] {
            assert!(!document.html.contains(forbidden));
        }
        assert_eq!(document.links, ["guide.md#start"]);
        assert_eq!(
            document.images,
            [Path::new("folder").join("brand mark.png")]
        );
        assert!(document.image("1").is_none());
    }

    #[test]
    fn html_attributes_cannot_create_markup_or_network_requests() {
        let markdown = r#"<img src="https://example.org/image.webp" srcset="https://example.org/2.webp" alt="&quot; onclick=&quot;run()"><svg><foreignObject><iframe src="https://example.org/"></iframe></foreignObject></svg>"#;
        let source = Document::from_source(markdown.into(), Some("folder/doc.md".into()));
        let document = ReadingHtml::new(&source, markdown);
        assert!(document.html.contains(r#"src="/image/unavailable""#));
        assert!(
            document
                .html
                .contains(r#"alt="&quot; onclick=&quot;run()""#)
        );
        assert!(!document.html.contains("https://"));
        assert!(!document.html.contains("<svg"));
        assert!(!document.html.contains("<iframe"));
    }

    #[test]
    fn known_text_formats_and_extensionless_names_are_plain_text() {
        for name in [
            "game.LOG",
            "a.InI",
            "app.cfg",
            "schema.json",
            "README",
            ".gitignore",
            "новый файл",
        ] {
            let path = Path::new(name);
            assert!(is_supported(path), "{name}");
            assert!(!is_markdown(path));
            assert_eq!(document_limit(path), DOCUMENT_LIMIT);
            assert_eq!(
                Document::absolute_path(path).unwrap().file_name(),
                path.file_name()
            );
        }
        for name in [
            "file.exe",
            "data.zip",
            "test.bin",
            "CON",
            "C:\\path\\log.txt:stream",
            "log.",
            "file.log ",
            "..",
        ] {
            assert!(!is_supported(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn control_checks_cover_all_vector_positions() {
        for b in 0u8..=127 {
            for at in 0..34 {
                let mut sample = vec![b'a'; 37];
                sample[at] = b;
                let sample = std::str::from_utf8(&sample).unwrap();
                assert_eq!(
                    has_binary_controls(sample),
                    matches!(b, 0..=8 | 11 | 14..=31 | 127),
                    "control {b} at {at}"
                );
            }
        }
        assert!(!has_binary_controls("текст\r\n\t🦀 café"));
        assert!(!validates_new_text_format(Path::new("log"), "bad\x03"));
    }

    #[test]
    fn rejects_device_names_before_opening_a_file() {
        for name in ["NUL.md", "cOn.md", "COM1.png", "LPT¹.webp", "AUX .svg"] {
            assert!(reserved_windows_name(name));
            assert!(
                read_limited(Path::new(name), 1)
                    .unwrap_err()
                    .to_string()
                    .contains("device")
            );
        }
        assert!(!reserved_windows_name("notes.md"));
        assert!(!reserved_windows_name("COM12.md"));
    }

    #[test]
    fn resolves_local_references_and_decodes_bom() {
        let folder = Path::new("project");
        assert_eq!(
            relative_path(folder, "../My%20Note.md#idea"),
            Some(folder.join("../My Note.md"))
        );
        for link in [
            "https://example.org",
            "//host/share",
            "C%3a/file.md",
            "%5c%5chost",
            "%00.md",
        ] {
            assert!(relative_path(folder, link).is_none(), "{link}");
        }
        assert_eq!(
            decode(vec![0xff, 0xfe, 0x16, 0x04]).unwrap(),
            ("Ж".into(), "UTF-16 LE"),
        );
        assert_eq!(
            decode(b"\xef\xbb\xbfHi".to_vec()).unwrap(),
            ("Hi".into(), "UTF-8 BOM"),
        );
        assert!(decode(b"\xff".to_vec()).is_err());
    }

    #[test]
    fn utf16_packing_checks_every_word_and_preserves_bom_and_endianness() {
        for little in [true, false] {
            let encode = |words: &[u16]| {
                let mut bytes = if little {
                    vec![0xff, 0xfe]
                } else {
                    vec![0xfe, 0xff]
                };
                for w in words {
                    let pair = if little {
                        w.to_le_bytes()
                    } else {
                        w.to_be_bytes()
                    };
                    bytes.extend_from_slice(&pair);
                }
                bytes
            };
            for len in [127, 128, 129, 143, 144, 145, 4097] {
                let source: Vec<_> = b"test\r\n\0~"
                    .iter()
                    .cycle()
                    .take(len)
                    .map(|&b| u16::from(b))
                    .collect();
                let expected = String::from_utf16(&source).unwrap();
                let (actual, encoding, stats) = decode_and_scan(encode(&source)).unwrap();
                assert_eq!(actual, expected);
                assert_eq!(encoding, if little { "UTF-16 LE" } else { "UTF-16 BE" });
                assert_eq!(stats, text_stats::scan(expected.as_bytes()));
                for index in [0, len / 2, len - 1] {
                    for replacement in [0x80, 0x401, 0xfeff, 0xd800, 0xdfff] {
                        let mut words = source.clone();
                        words[index] = replacement;
                        assert_eq!(
                            decode(encode(&words)).ok().map(|p| p.0),
                            String::from_utf16(&words).ok()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn decodes_big_endian_surrogates_and_rejects_truncated_utf16() {
        assert_eq!(
            decode(vec![0xfe, 0xff, 0xd8, 0x3e, 0xdd, 0x80]).unwrap(),
            ("🦀".into(), "UTF-16 BE"),
        );
        assert!(decode(vec![0xff, 0xfe, 0x04]).is_err());
        assert!(decode(vec![0xfe, 0xff, 0xd8, 0x3e]).is_err());
    }

    #[test]
    fn counts_editor_characters_and_distinguishes_line_endings() {
        for (source, line_ending, editor_chars) in [
            ("", "", 0),
            ("🦀\n", "LF", 2),
            ("x\ry\r", "CR", 4),
            ("a\r\né\r\n", "CRLF", 4),
            ("a\rb\r\nc\n", "Mixed", 6),
            ("\r\n\n", "Mixed", 2),
        ] {
            let document = Document::from_source(source.into(), None);
            assert_eq!(document.line_endings, line_ending);
            assert_eq!(document.char_count, source.chars().count());
            assert_eq!(document.editor_char_count, editor_chars);
        }
    }
}
