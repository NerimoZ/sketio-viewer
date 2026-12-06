use std::{fmt::Write, mem::MaybeUninit};

use crate::{
    live_markdown::{Line, Style},
    native_paint::Palette,
    text_tools::{self, Font},
};

const CHUNK_BYTES: usize = 4096;

pub struct PlainText<'a> {
    remaining: &'a str,
    output: String,
    consumed: usize,
    closed: bool,
    editable: bool,
}

impl<'a> PlainText<'a> {
    pub fn new(source: &'a str, palette: Palette, editable: bool) -> Self {
        let output = text_tools::with_font(|font| {
            let mut rtf = String::with_capacity(CHUNK_BYTES + 16);
            header(&mut rtf, font, palette);
            write_style(&mut rtf, scaled_style(Style::default(), font), None);
            rtf
        });
        Self {
            remaining: source,
            output,
            consumed: 0,
            closed: false,
            editable,
        }
    }

    pub fn finished(&self) -> bool {
        self.closed && self.consumed == self.output.len()
    }

    pub fn read(&mut self, output: &mut [MaybeUninit<u8>]) -> usize {
        if self.consumed == self.output.len() && !self.closed {
            self.refill();
        }
        let remaining = &self.output.as_bytes()[self.consumed..];
        let count = remaining.len().min(output.len());
        output[..count].write_copy_of_slice(&remaining[..count]);
        self.consumed += count;
        count
    }

    fn refill(&mut self) {
        self.output.clear();
        self.consumed = 0;
        while self.output.len() < CHUNK_BYTES && !self.remaining.is_empty() {
            let budget = CHUNK_BYTES - self.output.len() + 4;
            let end = self
                .remaining
                .floor_char_boundary(budget.min(self.remaining.len()));
            let chunk = &self.remaining[..end];
            let escape = first_rtf_escape(chunk.as_bytes());
            let start = escape.unwrap_or(end);
            self.output.push_str(&chunk[..start]);
            self.remaining = &self.remaining[start..];
            if escape.is_none() {
                continue;
            }
            let character = self.remaining.chars().next().unwrap();
            self.remaining = &self.remaining[character.len_utf8()..];
            match character {
                '\r' => {
                    self.remaining = self.remaining.strip_prefix('\n').unwrap_or(self.remaining);
                    self.output.push_str("\\par\n");
                }
                '\n' => self.output.push_str("\\par\n"),
                character => {
                    for &unit in character.encode_utf16(&mut [0; 2]).iter() {
                        write_unit(
                            &mut self.output,
                            if self.editable {
                                crate::editor_text::encode(unit)
                            } else {
                                unit
                            },
                        );
                    }
                }
            }
        }
        if self.remaining.is_empty() {
            // The importer consumes the final paragraph marker.
            self.output.push_str(r"\par}");
            self.closed = true;
        }
    }
}

fn first_rtf_escape(bytes: &[u8]) -> Option<usize> {
    let literal = |&b: &u8| matches!(b, b' '..=b'~') && !matches!(b, b'\\' | b'{' | b'}');
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::*;
        let (blocks, tail) = bytes.as_chunks::<16>();
        // x86-64 guarantees SSE2. Only load full blocks; the tail is scalar.
        unsafe {
            let below = _mm_set1_epi8(32);
            let above = _mm_set1_epi8(126);
            let slash = _mm_set1_epi8(b'\\' as i8);
            let open = _mm_set1_epi8(b'{' as i8);
            let close = _mm_set1_epi8(b'}' as i8);
            for (index, block) in blocks.iter().enumerate() {
                let v = _mm_loadu_si128(block.as_ptr().cast());
                let non_literal = _mm_or_si128(
                    // Bytes ≥128 are negative in this signed comparison.
                    _mm_or_si128(_mm_cmpgt_epi8(below, v), _mm_cmpgt_epi8(v, above)),
                    _mm_or_si128(
                        _mm_cmpeq_epi8(v, slash),
                        _mm_or_si128(_mm_cmpeq_epi8(v, open), _mm_cmpeq_epi8(v, close)),
                    ),
                );
                let mask = _mm_movemask_epi8(non_literal) as u32;
                if mask != 0 {
                    return Some(index * 16 + mask.trailing_zeros() as usize);
                }
            }
        }
        tail.iter()
            .position(|byte| !literal(byte))
            .map(|at| blocks.len() * 16 + at)
    }
    #[cfg(not(target_arch = "x86_64"))]
    bytes.iter().position(|byte| !literal(byte))
}

pub struct Paragraph {
    pub indent: i32,
    pub height: i32,
    pub padding: i32,
    pub collapsed: bool,
}

/// RichEdit interprets a literal LF as an ordinary paragraph break in
/// EM_REPLACESEL. A selection RTF stream can store the distinct UTF-16 unit.
pub fn selection_rtf(units: &[u16]) -> String {
    let mut rtf = String::from(r"{\rtf1\ansi\uc1{\fonttbl{\f2\fnil\cpg65001 Segoe UI;}}");
    let mut units = units.iter().copied().peekable();
    while let Some(unit) = units.next() {
        match unit {
            0 => break,
            13 | 10 => {
                if unit == 13 && units.peek() == Some(&10) {
                    units.next();
                }
                rtf.push_str(r"\par ");
            }
            other => write_unit(&mut rtf, crate::editor_text::encode(other)),
        }
    }
    rtf.push('}');
    rtf
}

pub enum ImportTarget {
    Document,
    Selection,
}

pub fn render(
    lines: &[Line],
    active: Option<usize>,
    palette: Palette,
    target: ImportTarget,
    mut paragraph: impl FnMut(&Line, bool) -> Paragraph,
) -> String {
    text_tools::with_font(|font| {
        let mut output = String::new();
        header(&mut output, font, palette);
        for (index, line) in lines.iter().enumerate() {
            let raw = Some(index) == active;
            let p = paragraph(line, raw);
            output.push_str(r"\pard\plain");
            if p.indent != 0 {
                let _ = write!(output, r"\li{}", p.indent);
            }
            if p.padding != 0 {
                let _ = write!(output, r"\sa{}", p.padding);
            }
            if p.collapsed {
                output.push_str(r"\sl-15\slmult0");
            } else if p.height != 0 {
                let _ = write!(output, r"\sl{}\slmult0", p.height);
            }
            let base = scaled_style(line.block.base, font);
            write_style(&mut output, base, None);
            if raw || line.runs.is_empty() {
                write_text(&mut output, line.text.encode_utf16());
            } else {
                let mut units = line.text.encode_utf16();
                let mut last = 0;
                for (range, formatting) in &line.runs {
                    let (start, end) = (range.start as usize, range.end as usize);
                    write_text(&mut output, units.by_ref().take(start - last));
                    output.push('{');
                    write_style(&mut output, scaled_style(*formatting, font), Some(base));
                    write_text(&mut output, units.by_ref().take(end - start));
                    output.push('}');
                    last = end;
                }
                write_text(&mut output, units);
            }
            if index + 1 < lines.len() {
                output.push_str("\\par\n");
            }
        }
        // Full-document import consumes the final paragraph marker. Selection import keeps it.
        if matches!(target, ImportTarget::Document) {
            output.push_str(r"\par");
        }
        output.push('}');
        output
    })
}

fn header(output: &mut String, font: &Font, palette: Palette) {
    output.push_str(r"{\rtf1\ansi\ansicpg1252\deff0\uc1{\fonttbl{\f0\fnil ");
    write_text(output, font.face.encode_utf16());
    output.push_str(r";}{\f1\fmodern Consolas;}{\f2\fnil\cpg65001 Segoe UI;}}{\colortbl;");
    for color in [palette.ink, palette.accent] {
        let _ = write!(
            output,
            r"\red{}\green{}\blue{};",
            color & 255,
            (color >> 8) & 255,
            (color >> 16) & 255
        );
    }
    output.push('}');
}

fn scaled_style(style: Style, font: &Font) -> Style {
    let height = if style.size == 0 {
        font.height
    } else {
        style.size * font.height / 220
    };
    Style {
        size: (height + 5) / 10,
        bold: style.bold || font.bold,
        italic: style.italic || font.italic,
        ..style
    }
}

fn write_style(output: &mut String, style: Style, base: Option<Style>) {
    // \plain clears character effects. Inline groups inherit the paragraph's style.
    let inherited = base.unwrap_or_default();
    // An explicit font resets RichEdit's fallback after a different script.
    output.push_str(if style.code { r"\f1" } else { r"\f0" });
    if base.is_none() || style.size != inherited.size {
        let _ = write!(output, r"\fs{}", style.size);
    }
    let accent_color = style.code || style.accent;
    if base.is_none() || accent_color != (inherited.code || inherited.accent) {
        output.push_str(if accent_color { r"\cf2" } else { r"\cf1" });
    }
    for (enabled, was_enabled, on, off) in [
        (style.bold, inherited.bold, r"\b", r"\b0"),
        (style.italic, inherited.italic, r"\i", r"\i0"),
        (style.strike, inherited.strike, r"\strike", r"\strike0"),
        (style.accent, inherited.accent, r"\ul", r"\ulnone"),
        (style.hidden, inherited.hidden, r"\v", r"\v0"),
    ] {
        if enabled != was_enabled {
            output.push_str(if enabled { on } else { off });
        }
    }
    output.push(' ');
}

fn write_text(output: &mut String, units: impl Iterator<Item = u16>) {
    for unit in units {
        write_unit(output, crate::editor_text::encode(unit));
    }
}

fn write_unit(output: &mut String, unit: u16) {
    match unit {
        9 => output.push_str(r"\tab "),
        // The ANSI font importer turns a literal LF back into a native CR.
        // The UTF-8 font entry keeps it distinct. Scope it to the break alone.
        10 => output.push_str(r"{\f2\u10?}"),
        32..=126 => {
            let ch = char::from(unit as u8);
            if matches!(ch, '\\' | '{' | '}') {
                output.push('\\');
            }
            output.push(ch);
        }
        _ => {
            write_signed_unit(output, unit as i16);
        }
    }
}

/// Write the same signed UTF-16 RTF control word without dynamic formatting
/// for every non-ASCII code unit. The longest word is \u-32768?.
fn write_signed_unit(output: &mut String, unit: i16) {
    let mut buffer = [0; 9];
    let mut at = buffer.len() - 1;
    buffer[at] = b'?';
    let mut remaining = unit.unsigned_abs();
    loop {
        at -= 1;
        buffer[at] = b'0' + (remaining % 10) as u8;
        remaining /= 10;
        if remaining == 0 {
            break;
        }
    }
    if unit.is_negative() {
        at -= 1;
        buffer[at] = b'-';
    }
    at -= 2;
    buffer[at..at + 2].copy_from_slice(b"\\u");
    // All initialized bytes in this suffix are visibly ASCII above.
    output.push_str(unsafe { std::str::from_utf8_unchecked(&buffer[at..]) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_control_words_match_the_formatter_for_every_utf16_unit() {
        let mut got = String::new();
        let mut wanted = String::new();
        for unit in i16::MIN..=i16::MAX {
            got.clear();
            wanted.clear();
            write_signed_unit(&mut got, unit);
            write!(wanted, r"\u{unit}?").unwrap();
            assert_eq!(got, wanted, "UTF-16 unit {unit}");
        }
    }

    #[test]
    fn vector_escape_finder_matches_every_byte_at_each_alignment_and_tail() {
        for len in 1..=49 {
            for at in 0..len {
                for byte in u8::MIN..=u8::MAX {
                    let mut sample = [b'p'; 49];
                    sample[at] = byte;
                    let literal =
                        matches!(byte, b' '..=b'~') && !matches!(byte, b'\\' | b'{' | b'}');
                    assert_eq!(first_rtf_escape(&sample[..len]), (!literal).then_some(at));
                }
            }
        }
    }
}
