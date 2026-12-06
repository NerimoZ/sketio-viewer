use windows_sys::Win32::Globalization::{FIND_FROMSTART, FindStringOrdinal};

use crate::rich_edit::CharRange;

const BLOCK: usize = 256;

#[derive(Default)]
struct Starts {
    blocks: Vec<Block>,
    len: usize,
}

enum Block {
    // All non-overlapping hits in this block form an arithmetic progression.
    Run { first: i32, stride: i32 },
    Values(Vec<i32>),
}

impl Block {
    fn get(&self, index: usize) -> i32 {
        match self {
            Self::Run { first, stride } => *first + *stride * index as i32,
            Self::Values(values) => values[index],
        }
    }

    fn push(&mut self, value: i32, index: usize) {
        if let Self::Run { first, stride } = self {
            if index == 1 {
                *stride = value - *first;
            } else if i64::from(value - *first) != i64::from(*stride) * index as i64 {
                let mut values = Vec::with_capacity(BLOCK);
                values.extend((0..index).map(|i| *first + *stride * i as i32));
                values.push(value);
                *self = Self::Values(values);
            }
        } else if let Self::Values(values) = self {
            values.push(value);
        }
    }
}

impl Starts {
    fn push(&mut self, value: usize) {
        let index = self.len % BLOCK;
        if index == 0 {
            self.blocks.push(Block::Run {
                first: value as i32,
                stride: 0,
            });
        } else {
            self.blocks.last_mut().unwrap().push(value as i32, index);
        }
        self.len += 1;
    }

    #[cfg(target_arch = "x86_64")]
    fn push_progression(&mut self, mut value: usize, mut count: usize, spacing: usize) {
        while count != 0 {
            let at = self.len % BLOCK;
            let take = count.min(BLOCK - at);
            if at == 0 {
                self.blocks.push(Block::Run {
                    first: value as i32,
                    stride: if take > 1 { spacing as i32 } else { 0 },
                });
            } else {
                let block = self.blocks.last_mut().unwrap();
                match block {
                    Block::Run { first, stride }
                        if at == 1 && i64::from(*first) + spacing as i64 == value as i64 =>
                    {
                        *stride = spacing as i32;
                    }
                    Block::Run { first, stride }
                        if *stride == spacing as i32
                            && i64::from(*first) + (at * spacing) as i64 == value as i64 => {}
                    Block::Values(values) => {
                        values.extend((0..take).map(|i| (value + i * spacing) as i32));
                    }
                    _ => {
                        for i in 0..take {
                            block.push((value + i * spacing) as i32, at + i);
                        }
                    }
                }
            }
            self.len += take;
            value += take * spacing;
            count -= take;
        }
    }

    fn get(&self, index: usize) -> i32 {
        self.blocks[index / BLOCK].get(index % BLOCK)
    }

    fn lower_bound(&self, threshold: i32) -> usize {
        let mut left = 0;
        let mut right = self.len;
        while left < right {
            let at = left + (right - left) / 2;
            if self.get(at) < threshold {
                left = at + 1;
            } else {
                right = at;
            }
        }
        left
    }

    #[cfg(test)]
    fn each(&self) -> impl Iterator<Item = i32> + '_ {
        self.blocks.iter().enumerate().flat_map(|(i, block)| {
            let len = (self.len - i * BLOCK).min(BLOCK);
            (0..len).map(move |j| block.get(j))
        })
    }
}

#[derive(Default)]
pub struct Matches {
    starts: Starts,
    size: i32,
}

impl Matches {
    pub fn new(text: &[u16], query: &str, case_sensitive: bool) -> Self {
        if query.is_empty() || text.len() > i32::MAX as usize {
            return Self::default();
        }
        let mut needle: Vec<_> = query.encode_utf16().collect();
        if needle.len() > text.len() {
            return Self::default();
        }
        let mut starts = Starts::default();
        if case_sensitive {
            find_exact::<false>(text, &needle, &mut starts);
        } else if query.is_ascii() && is_ascii(text) {
            needle.iter_mut().for_each(|word| *word = ascii_fold(*word));
            find_exact::<true>(text, &needle, &mut starts);
        } else {
            let mut at = 0;
            while at + needle.len() <= text.len() {
                let rest = &text[at..];
                // Preserve Windows ordinal case-insensitivity for all non-ASCII,
                // including a document whose query alone is ASCII.
                let index = unsafe {
                    FindStringOrdinal(
                        FIND_FROMSTART,
                        rest.as_ptr(),
                        rest.len() as i32,
                        needle.as_ptr(),
                        needle.len() as i32,
                        1,
                    )
                };
                if index < 0 {
                    break;
                }
                at += index as usize;
                starts.push(at);
                at += needle.len();
            }
        }
        Self {
            starts,
            size: needle.len() as i32,
        }
    }

    pub fn len(&self) -> usize {
        self.starts.len
    }

    pub fn empty(&self) -> bool {
        self.len() == 0
    }

    pub fn range(&self, index: usize) -> Option<CharRange> {
        (index < self.len()).then(|| {
            let start = self.starts.get(index);
            CharRange {
                start,
                end: start + self.size,
            }
        })
    }

    pub fn index(&self, range: CharRange) -> Option<usize> {
        if range.end.checked_sub(range.start)? != self.size {
            return None;
        }
        let index = self.starts.lower_bound(range.start);
        (index < self.len() && self.starts.get(index) == range.start).then_some(index)
    }

    pub fn next(&self, cursor: CharRange, backwards: bool, wrap: bool) -> Option<usize> {
        if self.empty() {
            return None;
        }
        if backwards {
            self.starts
                .lower_bound(cursor.start)
                .checked_sub(1)
                .or_else(|| wrap.then_some(self.len() - 1))
        } else {
            let index = self.starts.lower_bound(cursor.end);
            if index < self.len() {
                Some(index)
            } else {
                wrap.then_some(0)
            }
        }
    }

    pub fn replace_all(&self, text: &[u16], replacement: &str, limit: usize) -> Option<Vec<u16>> {
        let replacement: Vec<_> = replacement.encode_utf16().collect();
        let size = text
            .len()
            .checked_sub(self.len().checked_mul(self.size as usize)?)?;
        let size = size.checked_add(self.len().checked_mul(replacement.len())?)?;
        if size > limit {
            return None;
        }
        let mut output = Vec::with_capacity(size.checked_add(1)?);
        let mut at = 0;
        for (i, block) in self.starts.blocks.iter().enumerate() {
            let count = (self.len() - i * BLOCK).min(BLOCK);
            if let Block::Run { first, stride } = block
                && (count == 1 || *stride == self.size)
            {
                output.extend_from_slice(text.get(at..*first as usize)?);
                repeat_units(&mut output, &replacement, count);
                at = *first as usize + count * self.size as usize;
            } else {
                for j in 0..count {
                    let start = block.get(j) as usize;
                    output.extend_from_slice(text.get(at..start)?);
                    output.extend_from_slice(&replacement);
                    at = start + self.size as usize;
                }
            }
        }
        output.extend_from_slice(text.get(at..)?);
        output.push(0);
        Some(output)
    }
}

fn repeat_units(output: &mut Vec<u16>, value: &[u16], count: usize) {
    match value {
        [] => {}
        [single] => output.resize(output.len() + count, *single),
        _ if count == 1 => output.extend_from_slice(value),
        _ => {
            let start = output.len();
            output.extend_from_slice(value);
            let mut written = 1;
            while written < count {
                let copy = written.min(count - written);
                output.extend_from_within(start..start + copy * value.len());
                written += copy;
            }
        }
    }
}

fn ascii_fold(word: u16) -> u16 {
    if (65..=90).contains(&word) {
        word | 32
    } else {
        word
    }
}

fn folded<const FOLD: bool>(word: u16) -> u16 {
    if FOLD { ascii_fold(word) } else { word }
}

fn is_ascii(text: &[u16]) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::*;
        let (chunks, rest) = text.as_chunks::<8>();
        // SAFETY: SSE2 is always available on x86-64, and each load
        // is within its array of exactly eight u16 values.
        unsafe {
            let mask = _mm_set1_epi16(!127);
            let zero = _mm_setzero_si128();
            for chunk in chunks {
                let words = _mm_loadu_si128(chunk.as_ptr().cast());
                if _mm_movemask_epi8(_mm_cmpeq_epi16(_mm_and_si128(words, mask), zero)) != 0xffff {
                    return false;
                }
            }
        }
        rest.iter().all(|&word| word <= 127)
    }
    #[cfg(not(target_arch = "x86_64"))]
    text.iter().all(|&word| word <= 127)
}

fn find_exact<const FOLD: bool>(text: &[u16], needle: &[u16], starts: &mut Starts) {
    if needle.len() > 32 {
        // Prefix lengths bound worst-case work on long periodic queries.
        let mut failure = vec![0; needle.len()];
        let mut prefix = 0;
        for at in 1..needle.len() {
            while prefix != 0 && needle[prefix] != needle[at] {
                prefix = failure[prefix - 1];
            }
            if needle[prefix] == needle[at] {
                prefix += 1;
            }
            failure[at] = prefix;
        }
        prefix = 0;
        for (at, &word) in text.iter().enumerate() {
            let word = folded::<FOLD>(word);
            while prefix != 0 && needle[prefix] != word {
                prefix = failure[prefix - 1];
            }
            if needle[prefix] == word {
                prefix += 1;
                if prefix == needle.len() {
                    starts.push(at + 1 - prefix);
                    prefix = 0; // Prior behavior intentionally skips overlaps.
                }
            }
        }
        return;
    }
    let final_start = text.len() - needle.len() + 1;
    let last = needle.len() - 1;
    let equal = |at| {
        if FOLD {
            text[at..at + needle.len()]
                .iter()
                .zip(needle)
                .all(|(&x, &y)| ascii_fold(x) == y)
        } else {
            &text[at..at + needle.len()] == needle
        }
    };
    let mut at = 0;
    #[cfg(target_arch = "x86_64")]
    while at + 8 <= final_start {
        use std::arch::x86_64::*;
        // SAFETY: both windows contain eight UTF-16 units. The last window
        // starts at at+last, which is why the guard uses final_start.
        let mut mask = unsafe {
            let input = |off| _mm_loadu_si128(text.as_ptr().add(off).cast());
            let check = |words, needle| {
                let words = if FOLD {
                    let above_a = _mm_cmpgt_epi16(words, _mm_set1_epi16(64));
                    let below_z = _mm_cmpgt_epi16(_mm_set1_epi16(91), words);
                    _mm_or_si128(
                        words,
                        _mm_and_si128(_mm_and_si128(above_a, below_z), _mm_set1_epi16(32)),
                    )
                } else {
                    words
                };
                _mm_cmpeq_epi16(words, _mm_set1_epi16(needle as i16))
            };
            let first = check(input(at), needle[0]);
            let found = if last != 0 {
                _mm_and_si128(first, check(input(at + last), needle[last]))
            } else {
                first
            };
            _mm_movemask_epi8(found) as u32 & 0x5555
        };
        if last <= 1 && mask == 0x5555 {
            starts.push_progression(at, 8 / needle.len(), needle.len());
            at += 8;
            continue;
        }
        let mut resume = at + 8;
        while mask != 0 {
            let bit = mask.trailing_zeros();
            mask &= mask - 1;
            let position = at + bit as usize / 2;
            if last <= 1 || equal(position) {
                starts.push(position);
                resume = resume.max(position + needle.len());
                let skip = ((position - at + needle.len()) * 2).min(16);
                mask &= !0u32 << skip;
            }
        }
        at = resume;
    }
    while at < final_start {
        if folded::<FOLD>(text[at]) == needle[0]
            && folded::<FOLD>(text[at + last]) == needle[last]
            && (last <= 1 || equal(at))
        {
            starts.push(at);
            at += needle.len();
        } else {
            at += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(text: &[u16], query: &str, folded: bool) -> Vec<i32> {
        let needle: Vec<_> = query.encode_utf16().collect();
        let mut positions = Vec::new();
        let mut start = 0;
        while start + needle.len() <= text.len() {
            let at = unsafe {
                FindStringOrdinal(
                    FIND_FROMSTART,
                    text[start..].as_ptr(),
                    (text.len() - start) as i32,
                    needle.as_ptr(),
                    needle.len() as i32,
                    i32::from(folded),
                )
            };
            if at < 0 {
                break;
            }
            start += at as usize;
            positions.push(start as i32);
            start += needle.len();
        }
        positions
    }

    #[test]
    fn exact_and_ascii_branches_match_ordinal_and_replace_across_blocks() {
        let mut state = 42u32;
        // Do not align a match/window boundary, an index block boundary, or
        // a surrogate pair to the start of the buffer in every fixture.
        let mut irregular = "é🌍::aaa ".repeat(20);
        for _ in 0..2100 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            irregular.push(match state >> 30 {
                0 => 'a',
                1 => 'A',
                2 => 'b',
                _ => '🌍',
            });
        }
        let fixtures = [
            ("a".repeat(8193), "a".into()),
            ("x-aa".repeat(1031), "aa".into()),
            ("x-AAa-B".repeat(1029), "aa".into()),
            ("x-Aé-_z 🌍 abc".repeat(601), "🌍".into()),
            ("a".repeat(8092), "a".repeat(33)),
            ("a".repeat(8092), format!("{}b", "a".repeat(100))),
            (irregular, "aa".into()),
            ("aAbABaABaaaAA".repeat(513), "Aa".into()),
            ("qwerty!\r\n0123".repeat(1019), "13".into()),
            (
                format!(" {}Z, {}", "abc".repeat(109), "AbC".repeat(11)),
                "aBc".repeat(11),
            ),
            ("ſ K ı i I K k S s".repeat(513), "k".into()),
        ];
        for (text, query) in fixtures {
            let units: Vec<_> = text.encode_utf16().collect();
            let query_len = query.encode_utf16().count();
            for exact in [true, false] {
                let hits = Matches::new(&units, &query, exact);
                let wanted = reference(&units, &query, !exact);
                assert_eq!(
                    hits.starts.each().collect::<Vec<_>>(),
                    wanted,
                    "query {query}, case {exact}"
                );
                assert_eq!(hits.len(), wanted.len());
                assert!(hits.range(wanted.len()).is_none());
                let mut expected = Vec::new();
                let mut prev = 0;
                for (i, start) in wanted.iter().copied().enumerate() {
                    let r = hits.range(i).unwrap();
                    assert_eq!((r.start, r.end), (start, start + query_len as i32));
                    assert_eq!(hits.index(r), Some(i));
                    assert_eq!(
                        hits.next(r, false, false),
                        (i + 1 < wanted.len()).then_some(i + 1)
                    );
                    assert_eq!(hits.next(r, false, true), Some((i + 1) % wanted.len()));
                    assert_eq!(hits.next(r, true, false), i.checked_sub(1));
                    assert_eq!(
                        hits.next(r, true, true),
                        Some((i + wanted.len() - 1) % wanted.len())
                    );
                    expected.extend_from_slice(&units[prev..start as usize]);
                    expected.extend("X🦀".encode_utf16());
                    prev = start as usize + query_len;
                }
                expected.extend_from_slice(&units[prev..]);
                assert!(
                    hits.replace_all(&units, "X🦀", expected.len() - 1)
                        .is_none()
                );
                let output = hits.replace_all(&units, "X🦀", expected.len()).unwrap();
                expected.push(0);
                assert_eq!(output, expected);
            }
        }
    }

    #[test]
    fn dense_regular_matches_store_one_run_per_block() {
        let text = vec![b'x' as u16; 2_097_157];
        let matches = Matches::new(&text, "X", false);
        assert_eq!(matches.len(), text.len());
        assert_eq!(matches.starts.blocks.len(), text.len().div_ceil(BLOCK));
        assert!(
            matches
                .starts
                .blocks
                .iter()
                .all(|block| matches!(block, Block::Run { .. }))
        );
        assert_eq!(matches.range(BLOCK).unwrap().start, BLOCK as i32);
        assert_eq!(
            matches.range(text.len() - 1).unwrap().end,
            text.len() as i32
        );
        let removed = matches.replace_all(&text, "", 0).unwrap();
        assert_eq!(removed, [0]);
    }

    #[test]
    fn find_and_replace_use_native_utf16_ranges_and_respect_case_and_wrap() {
        let source: Vec<_> = "🦀 Яма яма".encode_utf16().collect();
        let results = Matches::new(&source, "яма", false);
        assert_eq!(results.len(), 2);
        let first = results.range(0).unwrap();
        let last = results.range(1).unwrap();
        assert_eq!((first.start, first.end), (3, 6));
        assert_eq!(results.next(last, false, false), None);
        assert_eq!(results.next(last, false, true), Some(0));
        assert_eq!(results.next(first, true, true), Some(1));
        assert_eq!(Matches::new(&source, "яма", true).len(), 1);
        assert!(results.replace_all(&source, "test", 4).is_none());
        let replaced = results.replace_all(&source, "!", 100).unwrap();
        assert_eq!(
            String::from_utf16_lossy(&replaced[..replaced.len() - 1]),
            "🦀 ! !"
        );
    }
}
