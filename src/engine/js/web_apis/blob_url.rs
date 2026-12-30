//! Shared registry for `blob:` URLs created by `URL.createObjectURL`.
//!
//! The registry is process-wide and thread-safe so the JS runtime thread,
//! the browser resource loader, and later worker threads resolve the same
//! entries. Each entry records the origin that created it; a URL only
//! resolves when its embedded origin matches the stored creator origin.

use crate::engine::origin::Origin;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

struct BlobEntry {
    origin: String,
    data: String,
    mime: String,
}

static BLOB_URLS: LazyLock<Mutex<HashMap<String, BlobEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock_registry() -> std::sync::MutexGuard<'static, HashMap<String, BlobEntry>> {
    BLOB_URLS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Splits `blob:<origin>/<uuid>` into `(origin, uuid)`.
fn split_blob_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("blob:")?;
    let (origin, uuid) = rest.rsplit_once('/')?;
    if origin.is_empty() || uuid.is_empty() {
        return None;
    }
    Some((origin, uuid))
}

fn new_uuid() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos() as u64)
            .unwrap_or(0);
        bytes[..8].copy_from_slice(&nanos.to_le_bytes());
        bytes[8..].copy_from_slice(&(counter ^ nanos.rotate_left(17)).to_le_bytes());
    }
    // RFC 4122 version 4 layout.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Registers `data` with its MIME type and returns `blob:<origin>/<uuid>`.
pub(crate) fn create_blob_url(origin: &str, data: String, mime: String) -> String {
    let uuid = new_uuid();
    let url = format!("blob:{origin}/{uuid}");
    lock_registry().insert(
        uuid,
        BlobEntry {
            origin: origin.to_string(),
            data,
            mime,
        },
    );
    url
}

/// Removes the entry for `url`. Unknown or malformed URLs are ignored.
pub(crate) fn revoke_blob_url(url: &str) {
    let Some((origin, uuid)) = split_blob_url(url.trim()) else {
        return;
    };
    let mut registry = lock_registry();
    if registry
        .get(uuid)
        .is_some_and(|entry| entry.origin == origin)
    {
        registry.remove(uuid);
    }
}

/// Returns `(data, mime)` for a live blob URL whose origin matches the entry.
pub(crate) fn resolve_blob_url(url: &str) -> Option<(String, String)> {
    let (origin, uuid) = split_blob_url(url)?;
    let registry = lock_registry();
    let entry = registry.get(uuid)?;
    if entry.origin != origin {
        return None;
    }
    Some((entry.data.clone(), entry.mime.clone()))
}

/// Returns the serialized origin embedded in `blob:<origin>/<uuid>`.
pub(crate) fn blob_url_origin(url: &str) -> Option<String> {
    split_blob_url(url).map(|(origin, _)| origin.to_string())
}

/// Returns the MIME type recorded for a live blob URL.
pub(crate) fn blob_url_mime(url: &str) -> Option<String> {
    let (origin, uuid) = split_blob_url(url)?;
    let registry = lock_registry();
    let entry = registry.get(uuid)?;
    (entry.origin == origin).then(|| entry.mime.clone())
}

/// Whether `initiator` may read a `blob:` URL.
///
/// Network tuple origins must match the URL's embedded origin. For an opaque
/// origin (serialized as `null`), the URL is readable only from an opaque
/// initiating context. Opaque origins have no stable identity string, so this
/// matches the engine's origin model (`Origin::is_opaque`).
pub(crate) fn blob_url_allows_origin(url: &str, initiator: &Origin) -> bool {
    let Some((origin, _)) = split_blob_url(url) else {
        return false;
    };
    if origin == "null" {
        initiator.is_opaque()
    } else {
        !initiator.is_opaque() && initiator.ascii_serialization() == origin
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn created_blob_url_resolves_until_revoked() {
        let url = create_blob_url(
            "https://example.test",
            "hello".to_string(),
            "text/plain".to_string(),
        );
        assert!(url.starts_with("blob:https://example.test/"));
        assert_eq!(
            resolve_blob_url(&url),
            Some(("hello".to_string(), "text/plain".to_string()))
        );
        assert_eq!(blob_url_mime(&url).as_deref(), Some("text/plain"));
        revoke_blob_url(&url);
        assert_eq!(resolve_blob_url(&url), None);
        assert_eq!(blob_url_mime(&url), None);
    }

    #[test]
    fn blob_url_requires_matching_embedded_origin() {
        let url = create_blob_url("https://example.test", "data".to_string(), String::new());
        let uuid = url.rsplit_once('/').unwrap().1;
        let forged = format!("blob:https://other.test/{uuid}");
        assert_eq!(resolve_blob_url(&forged), None);
        assert_eq!(
            resolve_blob_url(&url),
            Some(("data".to_string(), String::new()))
        );
        revoke_blob_url(&forged);
        // A revoked URL whose origin does not match the entry stays live.
        assert_eq!(
            resolve_blob_url(&url),
            Some(("data".to_string(), String::new()))
        );
        revoke_blob_url(&url);
    }

    #[test]
    fn malformed_and_unknown_blob_urls_are_ignored() {
        assert_eq!(resolve_blob_url("https://example.test/x"), None);
        assert_eq!(resolve_blob_url("blob:"), None);
        assert_eq!(resolve_blob_url("blob:https://example.test/"), None);
        revoke_blob_url("not a url");
        assert!(!blob_url_allows_origin("not a url", &Origin::opaque()));
    }

    #[test]
    fn origin_check_limits_reading_to_creator_origin() {
        let same = Origin::from_url_string("https://example.test/page");
        let other = Origin::from_url_string("https://other.test/page");
        let opaque = Origin::opaque();
        let net_url = create_blob_url("https://example.test", "x".to_string(), String::new());
        assert!(blob_url_allows_origin(&net_url, &same));
        assert!(!blob_url_allows_origin(&net_url, &other));
        assert!(!blob_url_allows_origin(&net_url, &opaque));

        let null_url = create_blob_url("null", "y".to_string(), String::new());
        assert!(blob_url_allows_origin(&null_url, &opaque));
        assert!(!blob_url_allows_origin(&null_url, &same));

        revoke_blob_url(&net_url);
        revoke_blob_url(&null_url);
    }
}
