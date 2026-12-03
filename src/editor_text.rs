//! A one-code-unit projection for characters that Windows RichEdit rewrites.
//! Unpaired high surrogates cannot occur in a valid UTF-8/UTF-16 document.
//! Valid surrogate pairs are always left intact, including pairs whose first
//! unit is also used as an escape.

use std::borrow::Cow;

pub fn encode(unit: u16) -> u16 {
    match unit {
        // RichEdit lays both out as distinct, editable line breaks. Literal LF
        // must be imported through RTF; native plain-text import converts it to CR.
        0x2028 => 0x0008,
        0x2029 => 0x000a,
        0x0008 => 0xd800,
        0x0007 => 0xd802,
        0xfdd0..=0xfdef => 0xd810 + (unit - 0xfdd0),
        0xfff9..=0xffff => 0xd830 + (unit - 0xfff9),
        other => other,
    }
}

pub fn encode_units(units: &[u16]) -> Cow<'_, [u16]> {
    if units.iter().any(|&u| encode(u) != u) {
        Cow::Owned(units.iter().copied().map(encode).collect())
    } else {
        Cow::Borrowed(units)
    }
}

// Plain-text Windows APIs convert every LF to CR. This alternate representation
// keeps the original character when the RTF importer cannot accept a selection.
pub fn plain_fallback(unit: u16) -> u16 {
    if unit == 0x2029 { 0xd801 } else { encode(unit) }
}

pub fn needs_encoding(text: &str) -> bool {
    text.chars()
        .any(|c| u16::try_from(u32::from(c)).is_ok_and(|unit| encode(unit) != unit))
}

pub fn decode(units: &mut [u16]) -> bool {
    let mut changed = false;
    let mut at = 0;
    while at < units.len() {
        let unit = units[at];
        if matches!(unit, 0xd800..=0xdbff)
            && units
                .get(at + 1)
                .is_some_and(|next| matches!(next, 0xdc00..=0xdfff))
        {
            at += 2;
            continue;
        }
        units[at] = match unit {
            0x0008 => 0x2028,
            0x000a => 0x2029,
            0xd800 => 0x0008,
            0xd801 => 0x2029, // Plain-text fallback if native RTF import failed.
            0xd802 => 0x0007,
            0xd810..=0xd82f => 0xfdd0 + (unit - 0xd810),
            0xd830..=0xd836 => 0xfff9 + (unit - 0xd830),
            other => other,
        };
        changed |= units[at] != unit;
        at += 1;
    }
    changed
}
