use core::fmt;
use core::hash::{Hash, Hasher};
use core::ops::Deref;

use crate::types::CodecError;

/// Returns `true` if `c` has a native glyph in the firmware `FONT_5X8` table:
/// printable ASCII (`U+0020..=U+007E`), Cyrillic (`U+0400..=U+045F`, covering
/// `А-Я`, `а-я`, `Ё/ё`, `Є/є`, `І/і`, `Ї/ї`), and Ukrainian `Ґ`/`ґ` (`U+0490..=U+0491`).
#[inline]
pub const fn is_supported_char(c: char) -> bool {
    matches!(c, '\u{0020}'..='\u{007E}' | '\u{0400}'..='\u{045F}' | '\u{0490}' | '\u{0491}')
}

enum Normalized {
    Char(char),
    Str(&'static str),
}

#[inline]
const fn normalize_char(c: char) -> Normalized {
    if is_supported_char(c) {
        return Normalized::Char(c);
    }

    match c {
        // Whitespace and control line breaks -> ASCII space.
        '\t' | '\n' | '\r' | '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{3000}' => {
            Normalized::Char(' ')
        }
        // Typographic dashes and mathematical minus -> ASCII hyphen-minus.
        '\u{2010}'..='\u{2015}' | '\u{2212}' => Normalized::Char('-'),
        // Typographic single quotes & Ukrainian modifier letter apostrophe (`ʼ`).
        '\u{02BC}' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\u{2032}' => {
            Normalized::Char('\'')
        }
        // Typographic double quotes & guillemets (`«`, `»`).
        '\u{00AB}' | '\u{00BB}' | '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}'
        | '\u{2033}' => Normalized::Char('"'),
        // Horizontal ellipsis -> three ASCII dots.
        '\u{2026}' => Normalized::Str("..."),
        // Common symbols with straightforward ASCII equivalents.
        '\u{00D7}' => Normalized::Char('x'),
        '\u{2022}' | '\u{00B7}' => Normalized::Char('*'),
        '\u{2116}' => Normalized::Char('#'),
        // Any other unsupported codepoint (emoji, CJK, control chars, etc.) -> `?`.
        _ => Normalized::Char('?'),
    }
}

/// Fixed-capacity, allocation-free UTF-8 string for `#![no_std]` wire messages.
///
/// Guarantees:
/// - Stored bytes `buf[..len]` are always valid UTF-8.
/// - Unused tail bytes `buf[len..N]` are always zeroed (`0x00`).
/// - [`BoundedStr::from_str_lossy`] preserves ASCII + Cyrillic/Ukrainian glyphs,
///   normalizes typographic punctuation, replaces unsupported codepoints with `?`,
///   and truncates strictly on UTF-8 character boundaries.
#[derive(Copy, Clone)]
pub struct BoundedStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> BoundedStr<N> {
    /// Create an empty `BoundedStr`.
    #[inline]
    pub const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    /// Normalize and truncate an arbitrary UTF-8 string to fit within `N` bytes.
    ///
    /// Preserves ASCII + Cyrillic/Ukrainian (`А-Я`, `а-я`, `Є/є`, `І/і`, `Ї/ї`,
    /// `Ґ/ґ`, `Ё/ё`), normalizes typographic dashes/quotes/ellipsis/apostrophes,
    /// replaces unsupported glyphs with `?`, and never splits a multi-byte UTF-8
    /// character across the `N`-byte boundary.
    pub fn from_str_lossy(input: &str) -> Self {
        let mut out = Self::new();
        for ch in input.chars() {
            match normalize_char(ch) {
                Normalized::Char(c) => {
                    if !out.try_push_char(c) {
                        break;
                    }
                }
                Normalized::Str(s) => {
                    if !out.try_push_str(s) {
                        break;
                    }
                }
            }
        }
        out
    }

    /// Decode strictly from raw wire bytes, validating length and UTF-8.
    pub fn from_utf8_bytes(bytes: &[u8]) -> Result<Self, CodecError> {
        if bytes.len() > N {
            return Err(CodecError::InvalidPayloadLength {
                expected: N,
                actual: bytes.len(),
            });
        }
        if core::str::from_utf8(bytes).is_err() {
            return Err(CodecError::InvalidUtf8);
        }
        let mut buf = [0u8; N];
        buf[..bytes.len()].copy_from_slice(bytes);
        Ok(Self {
            buf,
            len: bytes.len(),
        })
    }

    /// Attempt to append a single character if its UTF-8 encoding fits in `N`.
    #[inline]
    pub fn try_push_char(&mut self, c: char) -> bool {
        let char_len = c.len_utf8();
        if self.len + char_len > N {
            return false;
        }
        let mut tmp = [0u8; 4];
        let encoded = c.encode_utf8(&mut tmp).as_bytes();
        self.buf[self.len..self.len + char_len].copy_from_slice(encoded);
        self.len += char_len;
        true
    }

    /// Attempt to append an entire string atomically if it fits in `N`.
    #[inline]
    pub fn try_push_str(&mut self, s: &str) -> bool {
        let bytes = s.as_bytes();
        if self.len + bytes.len() > N {
            return false;
        }
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        true
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        // Safety invariant: every write path (`new`, `from_utf8_bytes`, `try_push_char`,
        // `try_push_str`) writes only valid UTF-8 into `buf[..len]`.
        match core::str::from_utf8(&self.buf[..self.len]) {
            Ok(s) => s,
            Err(_) => unreachable!(),
        }
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub const fn capacity(&self) -> usize {
        N
    }
}

impl<const N: usize> Default for BoundedStr<N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Deref for BoundedStr<N> {
    type Target = str;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}

impl<const N: usize> AsRef<str> for BoundedStr<N> {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl<const N: usize> PartialEq for BoundedStr<N> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl<const N: usize> Eq for BoundedStr<N> {}

impl<const N: usize> PartialEq<str> for BoundedStr<N> {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl<const N: usize> PartialEq<&str> for BoundedStr<N> {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl<const N: usize> Hash for BoundedStr<N> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl<const N: usize> fmt::Display for BoundedStr<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<const N: usize> fmt::Debug for BoundedStr<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}
