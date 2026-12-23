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
