//! Pure module specifier resolution.
//!
//! Relative and absolute URLs resolve against the importing module's URL. Bare
//! specifiers resolve through an import map. Nothing here touches the DOM or
//! the network.

use std::collections::HashMap;

/// A minimal import map: exact names and trailing-slash prefixes.
#[derive(Debug, Default, Clone)]
pub struct ImportMap {
    imports: HashMap<String, String>,
}

impl ImportMap {
    pub fn new(entries: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            imports: entries.into_iter().collect(),
        }
    }

    /// Exact match first, then the longest trailing-slash prefix.
    fn lookup<'a>(&'a self, specifier: &'a str) -> Option<(&'a str, &'a str)> {
        if let Some((_key, value)) = self.imports.get_key_value(specifier) {
            return Some((value.as_str(), ""));
        }
        // Longest matching prefix wins, as in the Import Maps specification.
        self.imports
            .iter()
            .filter(|(key, _)| key.ends_with('/') && specifier.starts_with(key.as_str()))
            .max_by_key(|(key, _)| key.len())
            .map(|(key, value)| (value.as_str(), &specifier[key.len()..]))
    }
}

/// Resolves one specifier against `base`.
pub fn resolve_specifier(
    base: &str,
    specifier: &str,
    import_map: &ImportMap,
) -> Result<String, String> {
    let specifier = specifier.trim();
    if specifier.is_empty() {
        return Err("empty module specifier".to_string());
    }
    if specifier.starts_with("./") || specifier.starts_with("../") || specifier.starts_with('/') {
        let base = url::Url::parse(base)
            .map_err(|error| format!("invalid module base URL {base:?}: {error}"))?;
        return base
            .join(specifier)
            .map(|url| url.to_string())
            .map_err(|error| format!("cannot resolve {specifier:?} against {base}: {error}"));
    }
    if let Ok(absolute) = url::Url::parse(specifier) {
        return Ok(absolute.to_string());
    }
    match import_map.lookup(specifier) {
        Some((mapped, suffix)) => resolve_specifier(base, &format!("{mapped}{suffix}"), import_map),
        None => Err(format!("unmapped bare module specifier {specifier:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_urls() {
        assert_eq!(
            resolve_specifier(
                "https://example.test/a/b.js",
                "./c.js",
                &ImportMap::default()
            )
            .unwrap(),
            "https://example.test/a/c.js"
        );
        assert_eq!(
            resolve_specifier(
                "https://example.test/a/b.js",
                "../c.js",
                &ImportMap::default()
            )
            .unwrap(),
            "https://example.test/c.js"
        );
    }

    #[test]
    fn resolves_import_map_prefixes() {
        let map = ImportMap::new([("lib/".to_string(), "https://cdn.test/lib/".to_string())]);
        assert_eq!(
            resolve_specifier("https://example.test/a.js", "lib/x.js", &map).unwrap(),
            "https://cdn.test/lib/x.js"
        );
    }

    #[test]
    fn rejects_unmapped_bare_specifiers() {
        assert!(
            resolve_specifier("https://example.test/", "react", &ImportMap::default()).is_err()
        );
    }
}
