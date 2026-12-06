//! A valid UTF-8 string has one non-continuation byte per scalar value.
//! The byte scan can run before validation: only ASCII is accepted without
//! further checking; all other UTF-8 input must still pass String::from_utf8.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct TextStats {
    pub chars: usize,
    pub crlf: usize,
    pub has_nul: bool,
    pub non_ascii: bool,
    bare_cr: bool,
    bare_lf: bool,
}

impl TextStats {
    pub fn endings(&self) -> &'static str {
        match (self.crlf != 0, self.bare_lf, self.bare_cr) {
            (true, false, false) => "CRLF",
            (false, true, false) => "LF",
            (false, false, true) => "CR",
            (false, false, false) => "",
            _ => "Mixed",
        }
    }

    fn finish(&mut self, tail: &[u8], mut prev_cr: bool) {
        for &b in tail {
            self.chars += usize::from(b & 0xc0 != 0x80);
            self.crlf += usize::from(prev_cr && b == b'\n');
            self.bare_cr |= prev_cr && b != b'\n';
            self.bare_lf |= !prev_cr && b == b'\n';
            self.has_nul |= b == 0;
            self.non_ascii |= !b.is_ascii();
            prev_cr = b == b'\r';
        }
        self.bare_cr |= prev_cr;
    }
}

pub(super) fn scan(bytes: &[u8]) -> TextStats {
    let mut stats = TextStats::default();
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::*;
        // SSE2 is guaranteed by the x86-64 ABI, including on Windows.
        // SAFETY: each unaligned load is from a full 16-byte array; the
        // scalar tail never issues a vector load.
        unsafe {
            let zero = _mm_setzero_si128();
            let (chunks, tail) = bytes.as_chunks::<16>();
            let mut prev_cr = zero;
            let mut bare_lf = zero;
            let mut bare_cr = zero;
            let mut nul = zero;
            let mut high_bits = zero;
            // Byte lanes can hold 255 matches each before overflowing.
            // Reduce only once per group, not for every 16 input bytes.
            for group in chunks.chunks(255) {
                let mut pairs = zero;
                let mut continuation = zero;
                for chunk in group {
                    let v = _mm_loadu_si128(chunk.as_ptr().cast());
                    let cr = _mm_cmpeq_epi8(v, _mm_set1_epi8(13));
                    let lf = _mm_cmpeq_epi8(v, _mm_set1_epi8(10));
                    let after_cr = _mm_or_si128(_mm_slli_si128(cr, 1), _mm_srli_si128(prev_cr, 15));
                    pairs = _mm_sub_epi8(pairs, _mm_and_si128(after_cr, lf));
                    continuation =
                        _mm_sub_epi8(continuation, _mm_cmpgt_epi8(_mm_set1_epi8(-64), v));
                    bare_lf = _mm_or_si128(bare_lf, _mm_andnot_si128(after_cr, lf));
                    bare_cr = _mm_or_si128(bare_cr, _mm_andnot_si128(lf, after_cr));
                    nul = _mm_or_si128(nul, _mm_cmpeq_epi8(v, zero));
                    high_bits = _mm_or_si128(high_bits, v);
                    prev_cr = cr;
                }
                let sum = |counts| {
                    let sums = _mm_sad_epu8(counts, zero);
                    (_mm_cvtsi128_si64(sums) + _mm_cvtsi128_si64(_mm_srli_si128(sums, 8))) as usize
                };
                stats.chars += group.len() * 16 - sum(continuation);
                stats.crlf += sum(pairs);
            }
            stats.has_nul = _mm_movemask_epi8(nul) != 0;
            stats.non_ascii = _mm_movemask_epi8(high_bits) != 0;
            stats.bare_lf = _mm_movemask_epi8(bare_lf) != 0;
            stats.bare_cr = _mm_movemask_epi8(bare_cr) != 0;
            stats.finish(tail, _mm_movemask_epi8(prev_cr) & 0x8000 != 0);
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    stats.finish(bytes, false);
    stats
}
