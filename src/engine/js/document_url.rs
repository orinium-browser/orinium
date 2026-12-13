//! The document URL, and the only place the document's location lives.
//!
//! `location`, `window.origin` and `document.URL` all derive their values from
//! this type. No separate origin or path string is stored next to it, so they
//! cannot drift apart.

use std::fmt;
use std::ops::Deref;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentUrl(String);

impl DocumentUrl {
    pub fn new(url: &str) -> Self {
        Self(url.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Parsed URL, or `None` for an opaque or unparsable location.
    pub fn parsed(&self) -> Option<url::Url> {
        url::Url::parse(&self.0).ok()
    }

    /// ASCII serialization of the origin, or `"null"` when opaque.
    pub fn origin(&self) -> String {
        self.parsed()
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_else(|| "null".to_string())
    }
}

impl Default for DocumentUrl {
    fn default() -> Self {
        Self("about:blank".to_string())
    }
}

impl Deref for DocumentUrl {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for DocumentUrl {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DocumentUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
