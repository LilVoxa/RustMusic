//! Text helpers: normalising tag values, comparing names, stable ids and URL encoding.

use std::borrow::Borrow;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fmt;
use std::ops::Deref;
use std::path::Path;
use std::sync::Arc;

use serde::{Serialize, Serializer};

/// Text that never changes and is shared by its copies. A library names the same artists and
/// albums thousands of times: each name is held once.
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Text(Arc<str>);

/// The id of a track, kept in place: the 16 characters of a [`stable_id`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id([u8; 16]);

impl Id {
    /// The [`stable_id`] of `text`.
    pub fn of(text: &str) -> Self {
        let hash = stable_hash(text);
        let mut digits = [b'0'; 16];
        for (place, digit) in digits.iter_mut().enumerate() {
            let value = (hash >> (60 - 4 * place) & 0xf) as u8;
            *digit = if value < 10 {
                b'0' + value
            } else {
                b'a' + value - 10
            };
        }
        Self(digits)
    }
}

impl Deref for Id {
    type Target = str;

    fn deref(&self) -> &str {
        // Only hexadecimal digits are ever written.
        std::str::from_utf8(&self.0).unwrap_or_default()
    }
}

impl Deref for Text {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for Text {
    fn borrow(&self) -> &str {
        self
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Self {
        Self(text.into())
    }
}

impl From<String> for Text {
    fn from(text: String) -> Self {
        Self(text.into())
    }
}

impl AsRef<OsStr> for Text {
    fn as_ref(&self) -> &OsStr {
        OsStr::new(&**self)
    }
}

impl AsRef<Path> for Text {
    fn as_ref(&self) -> &Path {
        Path::new(&**self)
    }
}

macro_rules! like_text {
    ($($name:ty),*) => {$(
        impl $name {
            pub fn as_str(&self) -> &str {
                self
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&**self, out)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Debug::fmt(&**self, out)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self)
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                **self == *other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                **self == **other
            }
        }

        impl PartialEq<String> for $name {
            fn eq(&self, other: &String) -> bool {
                **self == **other
            }
        }
    )*};
}

like_text!(Text, Id);

/// Makes [`Text`]s, giving the same one for equal texts.
#[derive(Default)]
pub struct Texts(HashSet<Text>);

impl Texts {
    pub fn share(&mut self, text: &str) -> Text {
        if let Some(known) = self.0.get(text) {
            return known.clone();
        }
        let new = Text::from(text);
        self.0.insert(new.clone());
        new
    }
}

/// Trims and collapses runs of whitespace into one space.
pub fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Normalised and lower-cased form, used for case-insensitive identities and searches.
pub fn comparable(text: &str) -> String {
    normalize(text).to_lowercase()
}

/// Lower-cased letters, digits and single spaces only: `"AC/DC — Live!"` gives `"acdc live"`.
/// Used to compare names while ignoring case and punctuation.
pub fn folded(text: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let kept: String = word
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        if !kept.is_empty() {
            words.push(kept);
        }
    }
    words.join(" ")
}

/// Whether `outer` contains `inner` as whole words, both in [`folded`] form.
pub fn contains_words(outer: &str, inner: &str) -> bool {
    !inner.is_empty() && format!(" {outer} ").contains(&format!(" {inner} "))
}

/// A key made of several values in [`comparable`] form, for caches.
pub fn cache_key(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|part| comparable(part))
        .collect::<Vec<_>>()
        .join("\u{1f}")
}

/// A stable id for `text`: its 64-bit FNV-1a hash in 16 lower-case hexadecimal digits. The
/// result is the same on every run and every platform.
pub fn stable_id(text: &str) -> String {
    format!("{:016x}", stable_hash(text))
}

fn stable_hash(text: &str) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    text.bytes().fold(OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(PRIME)
    })
}

/// Percent-encodes a query parameter value: every byte except ASCII letters, digits and
/// `-._~` becomes `%XX`.
pub fn encode_query_value(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Shortens `text` to at most `max_chars` characters, adding `…` when it was cut.
pub fn truncate(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let mut short: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        short.push('…');
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_collapses_whitespace() {
        assert_eq!(normalize("  Daft \t Punk  "), "Daft Punk");
        assert_eq!(comparable("ÉTÉ  Indien"), "été indien");
    }

    #[test]
    fn folded_ignores_case_and_punctuation() {
        assert_eq!(folded("AC/DC — Live!"), "acdc live");
        assert_eq!(folded("Don't Stop"), "dont stop");
        assert_eq!(folded("Björk"), "björk");
        assert_eq!(folded("  ...  "), "");
    }

    #[test]
    fn contains_words_respects_word_boundaries() {
        assert!(contains_words("daft punk and friends", "daft punk"));
        assert!(contains_words("daft punk", "daft punk"));
        assert!(!contains_words("daft punks", "daft punk"));
        assert!(!contains_words("daft punk", ""));
    }

    #[test]
    fn cache_keys_ignore_case_and_spaces() {
        assert_eq!(
            cache_key(&[" Daft  Punk", "DISCOVERY"]),
            cache_key(&["daft punk", "discovery"])
        );
        assert_ne!(cache_key(&["a b", "c"]), cache_key(&["a", "b c"]));
    }

    #[test]
    fn stable_ids_are_fnv1a_hashes() {
        // Reference values of 64-bit FNV-1a.
        assert_eq!(stable_id(""), "cbf29ce484222325");
        assert_eq!(stable_id("a"), "af63dc4c8601ec8c");
        assert_eq!(stable_id("foobar"), "85944171f73967e8");
        assert_eq!(stable_id("album:x"), stable_id("album:x"));
        assert_ne!(stable_id("album:x"), stable_id("album:y"));
        for text in ["", "a", "foobar", "track:/m/é.mp3"] {
            assert_eq!(Id::of(text), stable_id(text));
        }
    }

    #[test]
    fn equal_texts_are_held_once() {
        let mut texts = Texts::default();
        let first = texts.share("Daft Punk");
        assert!(Arc::ptr_eq(&first.0, &texts.share("Daft Punk").0));
        assert_eq!(texts.share("daft punk"), "daft punk");
    }

    #[test]
    fn query_values_are_percent_encoded() {
        assert_eq!(encode_query_value("abc-._~XYZ09"), "abc-._~XYZ09");
        assert_eq!(
            encode_query_value("/music/A & B/01 #1?.mp3"),
            "%2Fmusic%2FA%20%26%20B%2F01%20%231%3F.mp3"
        );
        assert_eq!(
            encode_query_value(r"C:\Musique\été"),
            "C%3A%5CMusique%5C%C3%A9t%C3%A9"
        );
    }

    #[test]
    fn long_text_is_truncated() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("abcdef", 3), "abc…");
    }
}
