use cookie_store::CookieStore;
use serde_json::{json, Value};
use std::sync::Mutex;
use url::Url;

/// A thread-safe cookie jar.
#[derive(Debug, Default)]
pub struct CookieJar(Mutex<CookieStore>);

#[derive(Debug, Clone, PartialEq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
}

impl CookieJar {
    fn lock(&self) -> std::sync::MutexGuard<'_, CookieStore> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stores one `Set-Cookie` value. Cookies the URL may not set are ignored, as in a browser.
    pub fn store(&self, set_cookie: &str, url: &str) {
        let _ = self.set(set_cookie, url);
    }

    /// Like [`Self::store`], but says why a cookie was refused.
    pub fn set(&self, set_cookie: &str, url: &str) -> Result<(), String> {
        let url = Url::parse(url).map_err(|e| e.to_string())?;
        let stored = self.lock().parse(set_cookie, &url);
        stored.map(|_| ()).map_err(|e| e.to_string())
    }

    pub fn for_url(&self, url: &str) -> Vec<Cookie> {
        let Ok(url) = Url::parse(url) else {
            return vec![];
        };
        let store = self.lock();
        let mut found: Vec<_> = store.matches(&url).into_iter().map(convert).collect();
        found.sort_by(|a, b| {
            b.path
                .len()
                .cmp(&a.path.len())
                .then_with(|| a.name.cmp(&b.name))
        });
        found
    }

    pub fn all(&self) -> Vec<Cookie> {
        self.lock().iter_unexpired().map(convert).collect()
    }

    pub(crate) fn header(&self, url: &str) -> String {
        let pairs: Vec<_> = self
            .for_url(url)
            .iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        pairs.join("; ")
    }

    pub fn remove(&self, domain: &str, path: &str, name: &str) {
        self.lock().remove(domain, path, name);
    }

    pub fn clear(&self) {
        self.lock().clear();
    }

    pub fn to_json(&self) -> Value {
        // Session cookies are kept, because Postman keeps them between launches.
        let store = self.lock();
        store.iter_unexpired().map(|c| json!(c)).collect()
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let cookies: Vec<cookie_store::Cookie<'static>> =
            serde_json::from_value(value.clone()).ok()?;
        let store = CookieStore::from_cookies(cookies.into_iter().map(Ok::<_, ()>), false).ok()?;
        Some(Self(Mutex::new(store)))
    }
}

fn convert(c: &cookie_store::Cookie) -> Cookie {
    Cookie {
        name: c.name().into(),
        value: c.value().into(),
        domain: c
            .domain
            .as_cow()
            .map(|d| d.into_owned())
            .unwrap_or_default(),
        path: String::from(&c.path),
        secure: c.secure().unwrap_or(false),
        http_only: c.http_only().unwrap_or(false),
    }
}

/// A `Set-Cookie` header as the server sent it, whether or not the jar accepted it.
#[derive(Debug, Clone, PartialEq)]
pub struct SetCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    /// When it ends, in the words of the server.
    pub expires: String,
    pub http_only: bool,
    pub secure: bool,
}

impl SetCookie {
    /// `url` fills in the domain and path that the header leaves out.
    pub fn parse(header: &str, url: &str) -> Self {
        let mut parts = header.split(';').map(|p| {
            let (key, value) = p.split_once('=').unwrap_or((p, ""));
            (key.trim(), value.trim())
        });
        let (name, value) = parts.next().unwrap_or_default();
        let url = Url::parse(url).ok();
        let folder = url
            .as_ref()
            .and_then(|u| u.path().rsplit_once('/'))
            .map_or("", |(folder, _)| folder);
        let mut cookie = Self {
            name: name.into(),
            value: value.into(),
            domain: url.as_ref().and_then(Url::host_str).unwrap_or("").into(),
            path: if folder.is_empty() { "/" } else { folder }.into(),
            expires: "Session".into(),
            http_only: false,
            secure: false,
        };
        let mut has_age = false;
        for (key, value) in parts {
            match key.to_ascii_lowercase().as_str() {
                "domain" if !value.is_empty() => {
                    cookie.domain = value.trim_start_matches('.').into();
                }
                "path" if value.starts_with('/') => cookie.path = value.into(),
                // Max-Age wins over Expires, whichever comes first.
                "max-age" if value.parse::<i64>().is_ok() => {
                    cookie.expires = format!("{value} s after the response");
                    has_age = true;
                }
                "expires" if !has_age && !value.is_empty() => cookie.expires = value.into(),
                "httponly" => cookie.http_only = true,
                "secure" => cookie.secure = true,
                _ => {}
            }
        }
        cookie
    }
}

#[cfg(test)]
mod tests {
    use super::SetCookie;

    #[test]
    fn a_set_cookie_header_is_taken_apart() {
        let c = SetCookie::parse(
            "a=b=c; Domain=.x.test; Path=/p; Expires=Wed, 23 Dec 2026 15:14:08 GMT; HttpOnly; secure",
            "https://api.x.test/",
        );
        assert_eq!((&*c.name, &*c.value), ("a", "b=c"));
        assert_eq!((&*c.domain, &*c.path), ("x.test", "/p"));
        assert_eq!(c.expires, "Wed, 23 Dec 2026 15:14:08 GMT");
        assert!(c.http_only && c.secure);
    }

    #[test]
    fn missing_attributes_come_from_the_url() {
        let c = SetCookie::parse("a=1", "https://x.test/one/two?q=/z");
        assert_eq!((&*c.domain, &*c.path), ("x.test", "/one"));
        assert_eq!(c.expires, "Session");
        assert!(!c.http_only && !c.secure);
        assert_eq!(SetCookie::parse("a=1", "https://x.test").path, "/");
    }

    #[test]
    fn max_age_wins_over_expires() {
        for header in ["a=1; Max-Age=60; Expires=x", "a=1; Expires=x; Max-Age=60"] {
            let c = SetCookie::parse(header, "http://h/");
            assert_eq!(c.expires, "60 s after the response");
        }
    }
}
