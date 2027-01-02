//! Resolution for inline import maps. Addresses are relative to the map's
//! base URL, while lookups and scope selection use the referring script.
use serde_json::Value;
use std::collections::BTreeMap;
use url::Url;

#[derive(Default)]
pub(super) struct ImportMap {
    imports: Specifiers,
    scopes: BTreeMap<String, Specifiers>,
}

// An invalid address is a blocking match, not an invitation to fall back to a
// less specific map. Reverse lexical order visits longer matching prefixes first.
type Specifiers = BTreeMap<String, Option<Url>>;

fn url_like(base: &Url, value: &str) -> Option<Url> {
    if value.starts_with('/') || value.starts_with("./") || value.starts_with("../") {
        base.join(value).ok()
    } else {
        Url::parse(value).ok()
    }
}

fn specifiers(base: &Url, value: &Value) -> Result<Specifiers, &'static str> {
    let fields = value.as_object().ok_or("Specifier map must be an object")?;
    let mut entries = Specifiers::new();
    for (key, value) in fields {
        if key.is_empty() {
            continue;
        }
        let key = url_like(base, key)
            .map(String::from)
            .unwrap_or_else(|| key.clone());
        let target = value
            .as_str()
            .and_then(|s| url_like(base, s))
            .filter(|url| !key.ends_with('/') || url.as_str().ends_with('/'));
        entries.insert(key, target);
    }
    Ok(entries)
}

fn lookup(map: &Specifiers, name: &str, allow_prefix: bool) -> Result<Option<Url>, String> {
    for (key, target) in map.iter().rev() {
        if key != name && !(allow_prefix && key.ends_with('/') && name.starts_with(key)) {
            continue;
        }
        let target = target
            .as_ref()
            .ok_or_else(|| format!("Import map blocks {name:?}"))?;
        if name == key {
            return Ok(Some(target.clone()));
        }
        let result = target.join(&name[key.len()..]).map_err(|e| e.to_string())?;
        if !result.as_str().starts_with(target.as_str()) {
            return Err(format!(
                "Module specifier {name:?} escapes its mapped prefix"
            ));
        }
        return Ok(Some(result));
    }
    Ok(None)
}

impl ImportMap {
    pub(super) fn register(&mut self, source: &str, base: &Url) -> Result<(), String> {
        let value: Value = serde_json::from_str(source).map_err(|e| e.to_string())?;
        let fields = value.as_object().ok_or("Import map must be an object")?;
        // Validate the entire map before merging. Earlier keys take precedence.
        let imports = fields
            .get("imports")
            .map(|v| specifiers(base, v))
            .transpose()?
            .unwrap_or_default();
        let mut scopes = Vec::new();
        if let Some(value) = fields.get("scopes") {
            for (scope, entries) in value.as_object().ok_or("Scopes must be an object")? {
                let entries = specifiers(base, entries)?;
                if let Ok(prefix) = base.join(scope) {
                    scopes.push((prefix.to_string(), entries));
                }
            }
        }
        for (key, value) in imports {
            self.imports.entry(key).or_insert(value);
        }
        for (scope, entries) in scopes {
            let map = self.scopes.entry(scope).or_default();
            for (key, value) in entries {
                map.entry(key).or_insert(value);
            }
        }
        Ok(())
    }

    pub(super) fn resolve(&self, base: &Url, specifier: &str) -> Result<Url, String> {
        let url = url_like(base, specifier);
        let name = url.as_ref().map(Url::as_str).unwrap_or(specifier);
        let allow_prefix = url.as_ref().is_none_or(|url| {
            matches!(
                url.scheme(),
                "ftp" | "file" | "http" | "https" | "ws" | "wss"
            )
        });
        for (scope, map) in self.scopes.iter().rev() {
            if (base.as_str() == scope
                || (scope.ends_with('/') && base.as_str().starts_with(scope)))
                && let Some(url) = lookup(map, name, allow_prefix)?
            {
                return Ok(url);
            }
        }
        lookup(&self.imports, name, allow_prefix)?
            .or(url)
            .ok_or_else(|| format!("Cannot resolve module specifier {specifier:?} from {base}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_addresses_block_fallback_and_prefixes_cannot_escape() {
        let mut map = ImportMap::default();
        let base = Url::parse("https://example.test/app/").unwrap();
        map.register(
            r#"{"imports":{"lib/":"./v1/","lib/blocked":null,"./local.js":"./other.js"}}"#,
            &base,
        )
        .unwrap();
        map.register(r#"{"imports":{"lib/":"./v2/"}}"#, &base)
            .unwrap();
        assert_eq!(
            map.resolve(&base, "lib/a.js").unwrap().path(),
            "/app/v1/a.js"
        );
        assert_eq!(
            map.resolve(&base, "/app/local.js").unwrap().path(),
            "/app/other.js"
        );
        for name in [
            "lib/blocked",
            "lib/../escape.js",
            "lib/%2e%2e/escape.js",
            "unmapped",
        ] {
            assert!(map.resolve(&base, name).is_err(), "{name}");
        }
        assert!(
            map.register(r#"{"imports":{"bad":"./bad.js"},"scopes":[]}"#, &base)
                .is_err()
        );
        assert!(map.resolve(&base, "bad").is_err());
    }
}
