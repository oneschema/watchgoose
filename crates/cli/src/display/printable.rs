// SPDX-License-Identifier: MPL-2.0

use std::fmt::Write;
use unicode_width::UnicodeWidthStr;
use watchgoose_types::paths::PathBytes;

// <llm-prose>
/// Text escaped so it can't control the terminal.
///
/// File, trigger, and client names can contain anything, so all text passes through this
/// type before it's written:
///
/// - `a\nb` (a newline) becomes `a\u{a}b`.
/// - Invalid byte `0xff` becomes `\xff`.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Printable(String);

impl Printable {
    pub fn new(text: &str) -> Self {
        let mut printable = String::with_capacity(text.len());
        for c in text.chars() {
            if is_unsafe(c) {
                printable.extend(c.escape_unicode());
            } else {
                printable.push(c);
            }
        }
        Self(printable)
    }

    pub fn path(PathBytes(path): &PathBytes, home: Option<&PathBytes>) -> Self {
        let below_home = home
            .filter(|PathBytes(home)| home != b"/")
            .and_then(|PathBytes(home)| path.strip_prefix(home.as_slice()))
            .filter(|rest| rest.is_empty() || rest.starts_with(b"/"));
        let mut text = String::new();
        if below_home.is_some() {
            text.push('~');
        }
        for chunk in below_home.unwrap_or(path).utf8_chunks() {
            text.push_str(&Self::new(chunk.valid()).0);
            for byte in chunk.invalid() {
                write!(text, "\\x{byte:02x}").expect("a String accepts all writes");
            }
        }
        Self(text)
    }

    pub fn append(&mut self, other: &Self) {
        self.0.push_str(&other.0);
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    // <llm-prose>
    /// Our prose uses backticks to mark commands, so external text (such as from a
    /// project's `.watchmanconfig`) must not contain them.
    // </llm-prose>
    pub fn without_backticks(&self) -> String {
        self.0.replace('`', r"\u{60}")
    }

    pub fn width(&self) -> usize {
        self.0.width()
    }
}

// <llm-prose>
// Besides control characters, we also escape invisible characters and those that change
// text direction, because they can make one name look like another.
// </llm-prose>
fn is_unsafe(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}'
                | '\u{200b}'
                | '\u{200e}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{feff}'
        )
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn path(bytes: &[u8], home: Option<&str>) -> String {
        let home = home.map(|home| PathBytes(home.as_bytes().to_vec()));
        Printable::path(&PathBytes(bytes.to_vec()), home.as_ref()).0
    }

    #[test]
    fn only_what_could_deceive_is_escaped() {
        assert_eq!(path(b"/a\x1b[31m\xffb\n", None), r"/a\u{1b}[31m\xffb\u{a}");
        assert_eq!(Printable::new("\u{9b}31m \u{202e}").0, r"\u{9b}31m \u{202e}");
        for harmless in ["über", "u\u{308}ber", "日本語", "👩\u{200d}🚀", r"C:\x", "a b"]
        {
            assert_eq!(Printable::new(harmless).0, harmless);
        }
    }

    #[test]
    fn home_is_shortened() {
        let home = Some("/home/user");
        assert_eq!(path(b"/home/user", home), "~");
        assert_eq!(path(b"/home/user/dev", home), "~/dev");
        assert_eq!(path(b"/home/user2/dev", home), "/home/user2/dev");
        assert_eq!(path(b"/etc", Some("/")), "/etc");
    }
}
