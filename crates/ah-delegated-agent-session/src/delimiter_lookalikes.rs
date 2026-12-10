// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Neutralizes text that could pass for an `<untrusted_input>` envelope
//! tag, so untrusted text placed inside the envelope can neither close
//! it early nor open a forged one.
//!
//! [`crate::system_prompt::wrap_untrusted_input`] runs the inbound body
//! and every attribute value through [`neutralize`] before wrapping.
//!
//! # What counts as a tag lookalike
//!
//! The reader this guards against is an LLM, which does not parse the
//! prompt: it recognizes a tag roughly the way a person skimming the text
//! would.  So the match is lenient, and text is compared as a sequence of
//! perceived characters ([`Glyph`]s), where:
//!
//! - an escape stands for the character it encodes: an HTML character
//!   reference (a name in [`NAMED_REFERENCES`], or any decimal or
//!   hexadecimal reference; any case, `;` optional), a `%XX` percent
//!   escape (UTF-8 sequences included) or a `\uXXXX`, `\u{X…}`,
//!   `\UXXXXXXXX`, `\xXX` or `\x{X…}` escape.  An escape that decodes to
//!   an escape introducer (`&amp;`, `%25`, `&bsol;`) is decoded again
//!   together with the text after it, up to [`MAX_ESCAPE_NESTING`]
//!   times, so double-encoded text decodes as well;
//! - compatibility forms and lookalikes read as the ASCII character they
//!   resemble ([`fold_to_ascii`], [`glyph_of`]): fullwidth and small
//!   forms, the invisible Unicode tag characters that copy ASCII ("ASCII
//!   smuggling"), mathematical, circled and parenthesized letters,
//!   Cyrillic, Greek and Armenian homoglyphs and small capitals of the tag
//!   name's letters, and the angle brackets and slashes of other scripts;
//! - case is ignored;
//! - whitespace, invisible characters ([`is_invisible`]) and the
//!   separators `_`, `-`, `.`, the middle dots and their lookalikes are
//!   skipped inside a tag.
//!
//! A *tag lookalike* is an opening bracket followed, past any skipped
//! characters and slashes, by the letters `untrustedinput`, with skipped
//! characters allowed between the letters.  That covers the closing tag
//! (`</untrusted_input>`, `</ UNTRUSTED_INPUT >`,
//! `&lt;/untrusted_input&gt;`, `＜／ｕｎｔｒｕｓｔｅｄ＿ｉｎｐｕｔ＞`, ...), the
//! opening and self-closing tags, and longer tag names that start with
//! the name.
//!
//! # How a lookalike is neutralized
//!
//! Each lookalike, from its opening bracket through the tag name, and
//! through a closing bracket that follows it directly, is replaced with
//! [`REPLACEMENT`].  Everything else is kept byte for byte, so text with
//! no lookalike in it comes back unchanged (and unallocated).  The
//! decoding and folding above only decide *where* a lookalike is; they
//! never rewrite the text that is kept.
//!
//! [`REPLACEMENT`] holds no bracket, slash, escape introducer or tag
//! name, and it begins with a character that is neither skipped nor part
//! of a name.  So it cannot form a tag itself, a tag cannot be completed
//! across it, and text that ended next to it is read the same way as
//! before: the result holds no lookalike, and neutralizing it again
//! changes nothing.
//!
//! # Limits
//!
//! The lookalike rules are a deny-list over how a reader might perceive
//! the text, so a spelling outside them is kept: a homoglyph of a script
//! not covered, a superscript letter, a ligature standing for two letters
//! (`ﬆ`), a namespace prefix before the name (`</x:untrusted_input>`),
//! leetspeak.  Each scan stops at the next opening bracket and an escape
//! is decoded in bounded time, so the cost is linear in the length of
//! the text.

use std::borrow::Cow;

/// What [`neutralize`] puts in place of a tag lookalike.  See the module
/// docs for why it cannot form or complete a tag.
const REPLACEMENT: &str = "[delimiter removed]";

/// The envelope's tag name, `untrusted_input`, as [`Glyph::Alnum`]
/// letters: separators are skipped when a name is compared.
const TAG_NAME_LETTERS: &[u8] = b"untrustedinput";

/// How many times an escape that decodes to an escape introducer is
/// decoded again with the text after it (`&amp;lt;` → `&lt;` → `<`).
const MAX_ESCAPE_NESTING: usize = 4;

/// HTML named character references that decode to a character a tag
/// lookalike can be made of (a bracket, a slash, a separator, an
/// invisible character) or to an escape introducer.  Matched
/// case-insensitively and with the `;` optional, as lenient HTML parsers
/// do for the legacy names; the longest matching name wins.  See
/// <https://html.spec.whatwg.org/multipage/named-characters.html>.
const NAMED_REFERENCES: &[(&str, char)] = &[
    ("lt", '<'),
    ("gt", '>'),
    ("lang", '\u{27E8}'),
    ("rang", '\u{27E9}'),
    ("langle", '\u{27E8}'),
    ("rangle", '\u{27E9}'),
    ("lsaquo", '\u{2039}'),
    ("rsaquo", '\u{203A}'),
    ("laquo", '\u{AB}'),
    ("raquo", '\u{BB}'),
    ("sol", '/'),
    ("bsol", '\\'),
    ("frasl", '\u{2044}'),
    ("lowbar", '_'),
    ("underbar", '_'),
    ("hyphen", '\u{2010}'),
    ("dash", '\u{2010}'),
    ("ndash", '\u{2013}'),
    ("mdash", '\u{2014}'),
    ("minus", '\u{2212}'),
    ("period", '.'),
    ("tab", '\t'),
    ("newline", '\n'),
    ("nbsp", '\u{A0}'),
    ("ensp", '\u{2002}'),
    ("emsp", '\u{2003}'),
    ("thinsp", '\u{2009}'),
    ("shy", '\u{AD}'),
    ("zwnj", '\u{200C}'),
    ("zwj", '\u{200D}'),
    ("lrm", '\u{200E}'),
    ("rlm", '\u{200F}'),
    ("zerowidthspace", '\u{200B}'),
    ("nobreak", '\u{2060}'),
    ("amp", '&'),
    ("percnt", '%'),
];

/// How a lenient reader perceives one character of the text, or one
/// escape standing for a character.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Glyph {
    /// `<`, or a character that reads as one.
    Open,
    /// `>`, or a character that reads as one.
    Close,
    /// `/` or `\`, or a character that reads as one.
    Slash,
    /// Whitespace, an invisible character, or a word separator: skipped
    /// inside a tag.
    Skip,
    /// An ASCII letter (lowercased) or digit, or a character that reads
    /// as one.
    Alnum(u8),
    /// Anything else.
    Other,
}

/// One perceived character: its glyph, and the byte offset just past the
/// raw text it was read from.
#[derive(Debug, Clone, Copy)]
struct Token {
    glyph: Glyph,
    end: usize,
}

/// Replace every `untrusted_input` tag lookalike in `text` with
/// [`REPLACEMENT`]; see the module docs for what counts as one.  Returns
/// `text` itself when it holds none.
pub(crate) fn neutralize(text: &str) -> Cow<'_, str> {
    let mut neutralized: Option<String> = None;
    // Start of the text not yet copied into `neutralized`.
    let mut kept_from = 0;
    let mut at = 0;
    while let Some(token) = token_at(text, at) {
        let lookalike = if token.glyph == Glyph::Open {
            lookalike_end(text, token.end)
        } else {
            None
        };
        match lookalike {
            Some(end) => {
                let out = neutralized.get_or_insert_with(|| String::with_capacity(text.len()));
                out.push_str(&text[kept_from..at]);
                out.push_str(REPLACEMENT);
                kept_from = end;
                at = end;
            }
            None => at = token.end,
        }
    }
    match neutralized {
        None => Cow::Borrowed(text),
        Some(mut out) => {
            out.push_str(&text[kept_from..]);
            Cow::Owned(out)
        }
    }
}

/// If the text from byte `after_open` on, which follows an opening
/// bracket, completes a tag lookalike, the byte offset where the
/// lookalike ends.
fn lookalike_end(text: &str, after_open: usize) -> Option<usize> {
    let mut cursor = Cursor {
        text,
        at: after_open,
    };
    // `</`, `< /`, `<\/`: skipped characters and slashes before the name.
    cursor.eat_while(|glyph| matches!(glyph, Glyph::Skip | Glyph::Slash));
    for (index, &letter) in TAG_NAME_LETTERS.iter().enumerate() {
        if index > 0 {
            cursor.eat_while(|glyph| glyph == Glyph::Skip);
        }
        if !cursor.eat(|glyph| glyph == Glyph::Alnum(letter)) {
            return None;
        }
    }
    // The rest of a longer name that starts with this one.
    cursor.eat_while(|glyph| matches!(glyph, Glyph::Alnum(_)));
    let name_end = cursor.at;
    // A closing bracket that follows directly (`>`, ` >`, `/>`) belongs
    // to the tag as well.
    cursor.eat_while(|glyph| matches!(glyph, Glyph::Skip | Glyph::Slash));
    Some(if cursor.eat(|glyph| glyph == Glyph::Close) {
        cursor.at
    } else {
        name_end
    })
}

/// Reads the perceived characters of a text one at a time.
struct Cursor<'a> {
    text: &'a str,
    /// Byte offset of the next character to read.
    at: usize,
}

impl Cursor<'_> {
    /// Consume the next perceived character if `wanted` accepts its
    /// glyph; report whether it did.
    fn eat(&mut self, wanted: impl Fn(Glyph) -> bool) -> bool {
        match token_at(self.text, self.at) {
            Some(token) if wanted(token.glyph) => {
                self.at = token.end;
                true
            }
            _ => false,
        }
    }

    /// Consume perceived characters for as long as `wanted` accepts them.
    fn eat_while(&mut self, wanted: impl Fn(Glyph) -> bool + Copy) {
        while self.eat(wanted) {}
    }
}

/// The perceived character that starts at byte `at` of `text`, or `None`
/// at the end of the text.  `at` is always a character boundary.
fn token_at(text: &str, at: usize) -> Option<Token> {
    let c = text.get(at..)?.chars().next()?;
    let (decoded, end) = decode_escape(text, at).unwrap_or((c, at + c.len_utf8()));
    Some(Token {
        glyph: glyph_of(decoded),
        end,
    })
}

/// Decode the escape that starts at byte `start` of `text`, if one does,
/// into the character it stands for and the byte offset past it.  An
/// escape that decodes to an escape introducer is decoded again together
/// with the text after it, up to [`MAX_ESCAPE_NESTING`] times.
fn decode_escape(text: &str, start: usize) -> Option<(char, usize)> {
    let introducer = text.get(start..)?.chars().next()?;
    let (mut decoded, mut end) = decode_escape_body(introducer, text, start + 1)?;
    for _ in 0..MAX_ESCAPE_NESTING {
        match decode_escape_body(decoded, text, end) {
            Some((next, next_end)) => (decoded, end) = (next, next_end),
            None => break,
        }
    }
    Some((decoded, end))
}

/// Decode an escape whose introducer (`&`, `%` or `\`, all one byte) has
/// already been read and whose body starts at byte `at` of `text`.
/// Returns the character and the byte offset past the escape; `None`
/// when `introducer` is no introducer or the body is no escape.
fn decode_escape_body(introducer: char, text: &str, at: usize) -> Option<(char, usize)> {
    let decode: fn(&str) -> Option<(char, usize)> = match introducer {
        '&' => decode_character_reference,
        '%' => decode_percent_escape,
        '\\' => decode_backslash_escape,
        _ => return None,
    };
    let (decoded, len) = decode(text.get(at..)?)?;
    Some((decoded, at + len))
}

/// Decode the body of an HTML character reference (the text after `&`):
/// `#NNN`, `#xHHH` or a name from [`NAMED_REFERENCES`], any case, with
/// the `;` optional.  Numeric references to the C1 controls 0x8B and
/// 0x9B read as the angle quotation marks HTML maps them to.  Returns the
/// character and the body's length in bytes.
fn decode_character_reference(body: &str) -> Option<(char, usize)> {
    let bytes = body.as_bytes();
    let (decoded, len) = if bytes.first() == Some(&b'#') {
        let (radix, digits_from) = match bytes.get(1) {
            Some(b'x' | b'X') => (16, 2),
            _ => (10, 1),
        };
        let digits = bytes[digits_from..]
            .iter()
            .take_while(|b| char::from(**b).is_digit(radix))
            .count();
        if digits == 0 {
            return None;
        }
        // Leading zeros keep the value small however many there are; a
        // value past `u32` is no character.
        let value =
            body[digits_from..digits_from + digits].chars().try_fold(0u32, |value, digit| {
                value.checked_mul(radix)?.checked_add(digit.to_digit(radix)?)
            })?;
        // https://html.spec.whatwg.org/multipage/parsing.html#numeric-character-reference-end-state
        let decoded = match value {
            0x8B => '\u{2039}',
            0x9B => '\u{203A}',
            _ => char::from_u32(value)?,
        };
        (decoded, digits_from + digits)
    } else {
        let (name, decoded) = NAMED_REFERENCES
            .iter()
            .filter(|(name, _)| {
                bytes
                    .get(..name.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(name.as_bytes()))
            })
            .max_by_key(|(name, _)| name.len())?;
        (*decoded, name.len())
    };
    Some((decoded, len + usize::from(bytes.get(len) == Some(&b';'))))
}

/// Decode the body of a percent escape (the text after `%`): one `XX`
/// byte, or a UTF-8 sequence of them (`%EF%BC%9C`).  Returns the
/// character and the body's length in bytes.
fn decode_percent_escape(body: &str) -> Option<(char, usize)> {
    let first = hex_byte(body)?;
    let width = match first {
        0x00..=0x7F => 1,
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return None,
    };
    let mut bytes = [first, 0, 0, 0];
    let mut len = 2;
    for byte in bytes.iter_mut().take(width).skip(1) {
        *byte = hex_byte(body.get(len..)?.strip_prefix('%')?)?;
        len += 3;
    }
    let decoded = std::str::from_utf8(&bytes[..width]).ok()?.chars().next()?;
    Some((decoded, len))
}

/// The byte written as two hex digits at the start of `s`.
fn hex_byte(s: &str) -> Option<u8> {
    let digits = s.get(..2)?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u8::from_str_radix(digits, 16).ok()
}

/// Decode the body of a backslash escape (the text after `\`): `uXXXX`,
/// `UXXXXXXXX`, `xXX`, `u{X…}` or `x{X…}` (one to six hex digits).
/// Returns the character and the body's length in bytes.
fn decode_backslash_escape(body: &str) -> Option<(char, usize)> {
    let kind = *body.as_bytes().first()?;
    let (digits, len) = match kind {
        b'u' | b'x' if body.as_bytes().get(1) == Some(&b'{') => {
            let close = body.bytes().skip(2).take(7).position(|b| b == b'}')?;
            (body.get(2..2 + close)?, 2 + close + 1)
        }
        b'u' => (body.get(1..5)?, 5),
        b'U' => (body.get(1..9)?, 9),
        b'x' => (body.get(1..3)?, 3),
        _ => return None,
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let decoded = char::from_u32(u32::from_str_radix(digits, 16).ok()?)?;
    Some((decoded, len))
}

/// How a lenient reader perceives the character `c`.
fn glyph_of(c: char) -> Glyph {
    let c = fold_to_ascii(c);
    if c.is_ascii_alphanumeric() {
        // An ASCII character's code fits a byte.
        return Glyph::Alnum(c.to_ascii_lowercase() as u8);
    }
    match c {
        '<' | '\u{AB}' | '\u{2C2}' | '\u{1438}' | '\u{2039}' | '\u{2329}' | '\u{276C}'
        | '\u{276E}' | '\u{2770}' | '\u{27E8}' | '\u{27EA}' | '\u{2989}' | '\u{29FC}'
        | '\u{3008}' | '\u{300A}' | '\u{FE64}' => Glyph::Open,
        '>' | '\u{BB}' | '\u{2C3}' | '\u{1433}' | '\u{203A}' | '\u{232A}' | '\u{276D}'
        | '\u{276F}' | '\u{2771}' | '\u{27E9}' | '\u{27EB}' | '\u{298A}' | '\u{29FD}'
        | '\u{3009}' | '\u{300B}' | '\u{FE65}' => Glyph::Close,
        '/' | '\\' | '\u{2044}' | '\u{2215}' | '\u{2216}' | '\u{2571}' | '\u{2572}'
        | '\u{27CB}' | '\u{27CD}' | '\u{29F5}' | '\u{29F8}' | '\u{29F9}' | '\u{FE68}' => {
            Glyph::Slash
        }
        '_'
        | '-'
        | '.'
        | '\u{2010}'..='\u{2015}'
        | '\u{2017}'
        | '\u{203F}'
        | '\u{2040}'
        | '\u{2043}'
        | '\u{2212}'
        // Middle dots: `·`, `·`, `•`, `‧`, `∙`, `・`, `･`.
        | '\u{B7}'
        | '\u{387}'
        | '\u{2022}'
        | '\u{2027}'
        | '\u{2219}'
        | '\u{30FB}'
        | '\u{FF65}'
        | '\u{FE33}'
        | '\u{FE34}'
        | '\u{FE4D}'..='\u{FE4F}'
        | '\u{FE58}'
        | '\u{FE63}' => Glyph::Skip,
        c if c.is_whitespace() || is_invisible(c) => Glyph::Skip,
        _ => Glyph::Other,
    }
}

/// Whether `c` renders as nothing of its own: a control or format
/// character, a variation selector, a filler, or a combining mark (which
/// attaches to the letter before it).  The tag characters that stand for
/// printable ASCII never get here: [`fold_to_ascii`] reads them as the
/// ASCII they stand for.
fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{AD}'
                | '\u{300}'..='\u{36F}'
                | '\u{61C}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{17B4}'
                | '\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{1AB0}'..='\u{1AFF}'
                | '\u{1DC0}'..='\u{1DFF}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{20D0}'..='\u{20FF}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FE20}'..='\u{FE2F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

/// The ASCII character `c` is a compatibility form or a lookalike of, or
/// `c` itself.  Covers fullwidth forms, Unicode tag characters,
/// mathematical alphanumerics, circled and parenthesized letters, and
/// [`fold_homoglyph`].
fn fold_to_ascii(c: char) -> char {
    let code = u32::from(c);
    let folded = match code {
        // Fullwidth forms of ASCII: `＜`, `／`, `ｕ`, ...
        0xFF01..=0xFF5E => code - 0xFEE0,
        // Tag characters: invisible copies of printable ASCII.  They
        // render as nothing, but a model that reads them sees the ASCII,
        // so text spelled in them ("ASCII smuggling") reads as that ASCII.
        // https://www.unicode.org/charts/PDF/UE0000.pdf
        0xE0020..=0xE007E => code - 0xE0000,
        // Mathematical alphanumeric letters: 13 styles of `A`-`Z` then
        // `a`-`z` (`𝐮`, `𝑢`, `𝓊`, ...).
        0x1D400..=0x1D6A3 => {
            let letter = (code - 0x1D400) % 52;
            if letter < 26 {
                0x41 + letter
            } else {
                0x61 + letter - 26
            }
        }
        // Mathematical digits: 5 styles of `0`-`9`.
        0x1D7CE..=0x1D7FF => 0x30 + (code - 0x1D7CE) % 10,
        // Parenthesized and circled letters: `⒰`, `Ⓤ`, `ⓤ`.
        0x249C..=0x24B5 => 0x61 + (code - 0x249C),
        0x24B6..=0x24CF => 0x41 + (code - 0x24B6),
        0x24D0..=0x24E9 => 0x61 + (code - 0x24D0),
        _ => return fold_homoglyph(c),
    };
    char::from_u32(folded).unwrap_or(c)
}

/// The letter of the tag name (`u n t r s e d i p`) that `c` is a
/// homoglyph of, or `c` itself: Cyrillic, Greek and Armenian letters,
/// small capitals, Roman numerals and letterlike symbols listed as
/// confusable with them in Unicode's UTS #39 confusables data
/// (<https://www.unicode.org/Public/security/latest/confusables.txt>).
fn fold_homoglyph(c: char) -> char {
    match c {
        // ս υ ᴜ Ս
        '\u{57D}' | '\u{3C5}' | '\u{1D1C}' | '\u{54D}' => 'u',
        // ո ɴ Ν
        '\u{578}' | '\u{274}' | '\u{39D}' => 'n',
        // т τ ᴛ Т Τ
        '\u{442}' | '\u{3C4}' | '\u{1D1B}' | '\u{422}' | '\u{3A4}' => 't',
        // г ʀ ᴦ
        '\u{433}' | '\u{280}' | '\u{1D26}' => 'r',
        // ѕ ꜱ Ѕ ſ
        '\u{455}' | '\u{A731}' | '\u{405}' | '\u{17F}' => 's',
        // е ҽ ℯ ᴇ Е Ε ℰ
        '\u{435}' | '\u{4BD}' | '\u{212F}' | '\u{1D07}' | '\u{415}' | '\u{395}' | '\u{2130}' => 'e',
        // ԁ ⅾ ᴅ Ⅾ ⅆ
        '\u{501}' | '\u{217E}' | '\u{1D05}' | '\u{216E}' | '\u{2146}' => 'd',
        // і ı ɩ ι ⅰ ɪ ӏ І Ι Ӏ Ⅰ ℹ ⅈ İ
        '\u{456}' | '\u{131}' | '\u{269}' | '\u{3B9}' | '\u{2170}' | '\u{26A}' | '\u{4CF}'
        | '\u{406}' | '\u{399}' | '\u{4C0}' | '\u{2160}' | '\u{2139}' | '\u{2148}' | '\u{130}' => {
            'i'
        }
        // р ρ ᴘ Р Ρ ℙ
        '\u{440}' | '\u{3C1}' | '\u{1D18}' | '\u{420}' | '\u{3A1}' | '\u{2119}' => 'p',
        _ => c,
    }
}
