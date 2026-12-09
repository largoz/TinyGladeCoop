//! Parser for Valve's KeyValues text format, as used by Steam's `libraryfolders.vdf` and
//! `appmanifest_<appid>.acf`.
//!
//! Supported: quoted and unquoted strings, `{ }` nesting, `//` comments, the escapes
//! `\\ \" \n \t`, and `[$PLATFORM]` conditionals (skipped). Keys keep their case; lookups
//! ignore ASCII case, as Steam does.

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum Vdf {
    Str(String),
    Obj(Vec<(String, Vdf)>),
}

impl Vdf {
    /// First child with this key (ASCII case-insensitive).
    pub fn get(&self, key: &str) -> Option<&Vdf> {
        self.entries()
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    /// Follows a path of keys.
    pub fn path(&self, keys: &[&str]) -> Option<&Vdf> {
        keys.iter().try_fold(self, |node, key| node.get(key))
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Vdf::Str(s) => Some(s),
            Vdf::Obj(_) => None,
        }
    }

    /// Children of an object; empty for a string.
    pub fn entries(&self) -> &[(String, Vdf)] {
        match self {
            Vdf::Obj(items) => items,
            Vdf::Str(_) => &[],
        }
    }

    /// The string under `key`, if there is one.
    pub fn str_at(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Vdf::as_str)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub offset: usize,
    pub message: &'static str,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at byte {}", self.message, self.offset)
    }
}

impl std::error::Error for ParseError {}

/// Parses a whole document. The top level is an object of key/value pairs.
pub fn parse(text: &str) -> Result<Vdf, ParseError> {
    let mut parser = Parser {
        src: text.as_bytes(),
        pos: 0,
    };
    let items = parser.items(false)?;
    Ok(Vdf::Obj(items))
}

enum Token {
    Open,
    Close,
    Str(String),
}

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn error(&self, message: &'static str) -> ParseError {
        ParseError {
            offset: self.pos,
            message,
        }
    }

    fn skip_trivia(&mut self) {
        loop {
            while self.pos < self.src.len() && self.src[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            if self.src[self.pos..].starts_with(b"//") {
                while self.pos < self.src.len() && self.src[self.pos] != b'\n' {
                    self.pos += 1;
                }
                continue;
            }
            // `[$WIN32]`-style conditionals: skipped, the value before them is kept.
            if self.src.get(self.pos) == Some(&b'[') {
                while self.pos < self.src.len() && self.src[self.pos] != b']' {
                    self.pos += 1;
                }
                self.pos = (self.pos + 1).min(self.src.len());
                continue;
            }
            return;
        }
    }

    fn next_token(&mut self) -> Result<Option<Token>, ParseError> {
        self.skip_trivia();
        let Some(&byte) = self.src.get(self.pos) else {
            return Ok(None);
        };
        match byte {
            b'{' => {
                self.pos += 1;
                Ok(Some(Token::Open))
            }
            b'}' => {
                self.pos += 1;
                Ok(Some(Token::Close))
            }
            b'"' => self.quoted().map(|s| Some(Token::Str(s))),
            _ => Ok(Some(Token::Str(self.unquoted()))),
        }
    }

    fn quoted(&mut self) -> Result<String, ParseError> {
        self.pos += 1; // opening quote
        let mut out = Vec::new();
        loop {
            let Some(&byte) = self.src.get(self.pos) else {
                return Err(self.error("unterminated string"));
            };
            self.pos += 1;
            match byte {
                b'"' => break,
                b'\\' => {
                    let Some(&escaped) = self.src.get(self.pos) else {
                        return Err(self.error("unterminated escape"));
                    };
                    self.pos += 1;
                    out.push(match escaped {
                        b'n' => b'\n',
                        b't' => b'\t',
                        other => other, // \\ and \" (and anything else) stand for themselves
                    });
                }
                other => out.push(other),
            }
        }
        String::from_utf8(out).map_err(|_| self.error("string is not UTF-8"))
    }

    fn unquoted(&mut self) -> String {
        let start = self.pos;
        while let Some(&byte) = self.src.get(self.pos) {
            if byte.is_ascii_whitespace() || matches!(byte, b'{' | b'}' | b'"') {
                break;
            }
            self.pos += 1;
        }
        String::from_utf8_lossy(&self.src[start..self.pos]).into_owned()
    }

    fn items(&mut self, nested: bool) -> Result<Vec<(String, Vdf)>, ParseError> {
        let mut items = Vec::new();
        loop {
            let key = match self.next_token()? {
                None if nested => return Err(self.error("missing closing brace")),
                None => return Ok(items),
                Some(Token::Close) if nested => return Ok(items),
                Some(Token::Close) => return Err(self.error("unexpected closing brace")),
                Some(Token::Open) => return Err(self.error("expected a key, found an opening brace")),
                Some(Token::Str(key)) => key,
            };
            let value = match self.next_token()? {
                Some(Token::Open) => Vdf::Obj(self.items(true)?),
                Some(Token::Str(value)) => Vdf::Str(value),
                Some(Token::Close) | None => return Err(self.error("key without a value")),
            };
            items.push((key, value));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIBRARY_FOLDERS: &str = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"apps"
		{
			"228980"		"203812929"
		}
	}
	// a comment
	"1"
	{
		"path"		"/mnt/games/SteamLibrary"
		"label"		""
		"apps" { "2198150" "0" }
	}
}
"#;

    #[test]
    fn parses_library_folders_with_escaped_windows_path() {
        let doc = parse(LIBRARY_FOLDERS).unwrap();
        let root = doc.get("libraryfolders").unwrap();
        assert_eq!(root.entries().len(), 2);
        assert_eq!(
            root.path(&["0", "path"]).and_then(Vdf::as_str),
            Some(r"C:\Program Files (x86)\Steam")
        );
        assert_eq!(root.path(&["1", "path"]).and_then(Vdf::as_str), Some("/mnt/games/SteamLibrary"));
        assert_eq!(root.path(&["1", "label"]).and_then(Vdf::as_str), Some(""));
        assert_eq!(root.path(&["1", "apps", "2198150"]).and_then(Vdf::as_str), Some("0"));
    }

    #[test]
    fn lookup_ignores_ascii_case_and_keeps_order() {
        let doc = parse(r#""AppState" { "appid" "1" "AppID" "2" "installdir" "Tiny Glade" }"#).unwrap();
        let app = doc.get("appstate").unwrap();
        assert_eq!(app.str_at("APPID"), Some("1"), "first match wins");
        assert_eq!(app.str_at("InstallDir"), Some("Tiny Glade"));
    }

    #[test]
    fn unquoted_tokens_and_conditionals() {
        let doc = parse("key value [$WIN32]\nother { inner yes }").unwrap();
        assert_eq!(doc.str_at("key"), Some("value"));
        assert_eq!(doc.path(&["other", "inner"]).and_then(Vdf::as_str), Some("yes"));
    }

    #[test]
    fn rejects_malformed_documents() {
        assert_eq!(parse(r#""a" { "b" "c" "#).unwrap_err().message, "missing closing brace");
        assert_eq!(parse(r#""a" "b" }"#).unwrap_err().message, "unexpected closing brace");
        assert_eq!(parse(r#""a""#).unwrap_err().message, "key without a value");
        assert_eq!(parse(r#""a" "unterminated"#).unwrap_err().message, "unterminated string");
    }
}
