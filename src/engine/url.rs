//! URL resolution helpers shared by the engine and browser layers.

use url::Url;

/// Resolves `path` against `base_url`. An absolute URL is returned as-is;
/// a relative path is joined onto the base URL.
pub(crate) fn resolve_url(base_url: &Url, path: &str) -> Result<Url, url::ParseError> {
    if let Ok(url) = Url::parse(path) {
        return Ok(url);
    }
    base_url.join(path)
}
