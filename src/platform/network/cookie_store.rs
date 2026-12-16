//! In-memory cookies scoped to a single origin. A subdomain, different port,
//! or different scheme never inherits another origin's session.
use cookie_store::Cookie as StoredCookie;
use lru::LruCache;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use url::{Origin, Url};

const MAX_ORIGINS: usize = 128;
const MAX_COOKIES: usize = 100;
const MAX_COOKIE_BYTES: usize = 4096;

type Sessions = LruCache<Origin, Vec<StoredCookie<'static>>>;

#[derive(Clone)]
pub struct CookieStore {
    store: Arc<Mutex<Sessions>>,
}

impl std::fmt::Debug for CookieStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CookieStore").finish_non_exhaustive()
    }
}

impl Default for CookieStore {
    fn default() -> Self {
        Self::new()
    }
}

impl CookieStore {
    pub fn new() -> Self {
        Self {
            store: Arc::new(Mutex::new(LruCache::new(
                NonZeroUsize::new(MAX_ORIGINS).unwrap(),
            ))),
        }
    }

    pub fn clear(&self) {
        self.store.lock().unwrap().clear();
    }

    pub fn set_cookies(&self, url: &Url, cookie_headers: &[String]) {
        if !matches!(url.scheme(), "http" | "https") {
            return;
        }
        let mut store = self.store.lock().unwrap();
        for header in cookie_headers {
            if header.len() > MAX_COOKIE_BYTES || header.bytes().any(|b| b.is_ascii_control()) {
                continue;
            }
            let Ok(cookie) = StoredCookie::parse(header.as_str(), url) else {
                continue;
            };
            let name = cookie.name().to_ascii_lowercase();
            let secure = cookie.secure() == Some(true);
            if (secure && url.scheme() != "https")
                || (!secure
                    && (name.starts_with("__secure-")
                        || name.starts_with("__host-")
                        || cookie.same_site().is_some_and(|site| site.is_none())))
                || (name.starts_with("__host-")
                    && (cookie.domain().is_some() || cookie.path() != Some("/")))
                || ((name.starts_with("__http-") || name.starts_with("__host-http-"))
                    && !(secure && cookie.http_only() == Some(true)))
            {
                continue;
            }

            let jar = store.get_or_insert_mut(url.origin(), Vec::new);
            jar.retain(|entry| !entry.is_expired());
            let previous = jar.iter().position(|old| {
                old.name() == cookie.name() && old.path.as_ref() == cookie.path.as_ref()
            });
            if cookie.is_expired() {
                if let Some(i) = previous {
                    jar.remove(i);
                }
            } else if let Some(i) = previous {
                jar[i] = cookie.into_owned();
            } else {
                if jar.len() == MAX_COOKIES {
                    jar.remove(0);
                }
                jar.push(cookie.into_owned());
            }
        }
    }

    pub fn get_cookie_header(&self, url: &Url) -> Option<String> {
        let mut store = self.store.lock().unwrap();
        let jar = store.get_mut(&url.origin())?;
        jar.retain(|cookie| !cookie.is_expired());
        let mut matching: Vec<_> = jar.iter().filter(|cookie| cookie.matches(url)).collect();
        matching.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.len()));
        let header = matching
            .into_iter()
            .map(|cookie| format!("{}={}", cookie.name(), cookie.value()))
            .collect::<Vec<_>>()
            .join("; ");
        (!header.is_empty()).then_some(header)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_respect_paths_and_replacement_and_expiry() {
        let store = CookieStore::new();
        let page = Url::parse("https://a.test/tasks/new").unwrap();
        store.set_cookies(
            &page,
            &[
                "id=general; Path=/; HttpOnly; Secure".into(),
                "id=first; Path=/tasks".into(),
                "id=next; Path=/tasks".into(),
            ],
        );
        assert_eq!(
            store.get_cookie_header(&page).unwrap(),
            "id=next; id=general"
        );
        assert_eq!(
            store
                .get_cookie_header(&page.join("/tasks2").unwrap())
                .unwrap(),
            "id=general"
        );
        store.set_cookies(&page, &["id=; Path=/tasks; Max-Age=0".into()]);
        assert_eq!(store.get_cookie_header(&page).unwrap(), "id=general");
        store.set_cookies(
            &page,
            &["id=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT".into()],
        );
        assert!(store.get_cookie_header(&page).is_none());
    }

    #[test]
    fn sessions_do_not_cross_origins_or_accept_invalid_secure_cookies() {
        let store = CookieStore::new();
        let page = Url::parse("https://a.test/").unwrap();
        let plain = Url::parse("http://a.test/").unwrap();
        store.set_cookies(
            &page,
            &[
                "id=1; Secure; HttpOnly; Domain=a.test".into(),
                "bad=1; Domain=b.test".into(),
                "__Host-bad=1; Secure; Domain=a.test; Path=/".into(),
                "__Secure-bad=1".into(),
                "bad=1; SameSite=None".into(),
            ],
        );
        store.set_cookies(&plain, &["bad=1; Secure".into()]);
        assert_eq!(store.get_cookie_header(&page).unwrap(), "id=1");
        assert!(store.get_cookie_header(&plain).is_none());
        for other in [
            "https://a.test:8443/",
            "https://sub.a.test/",
            "https://b.test/",
        ] {
            assert!(
                store
                    .get_cookie_header(&Url::parse(other).unwrap())
                    .is_none()
            );
        }
    }
}
