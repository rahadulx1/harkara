//! Pages for the web view that shows HTML responses and `pm.visualizer`.

use serde_json::Value;

const HANDLEBARS: &str = include_str!("../../../js/vendor/handlebars.js");

/// Content comes from servers and imported collections, so no page may reach the app, files or
/// other pages. `sandbox` gives each one an origin of its own.
const NO_SCRIPTS: &str = "sandbox; script-src 'none'; object-src 'none'; frame-src 'none'";
const SCRIPTS: &str = "sandbox allow-scripts; object-src 'none'; frame-src 'none'; \
    default-src http: https: data: blob: 'unsafe-inline' 'unsafe-eval'";

#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub body: Vec<u8>,
    pub content_type: String,
    pub scripts: bool,
}

impl Page {
    /// An HTML response as the server sent it. Its scripts do not run.
    pub fn html(body: &[u8], content_type: &str) -> Self {
        Self {
            body: body.to_vec(),
            content_type: content_type.into(),
            scripts: false,
        }
    }

    /// Fills the template of `pm.visualizer.set` when the page opens.
    pub fn visualizer(v: &Value) -> Self {
        // `<` could end the script early.
        let data = v.to_string().replace('<', "\\u003c");
        let body = format!(
            "<!doctype html><meta charset=utf-8><script>{HANDLEBARS}</script><script>\
            (() => {{ const v = {data}; let page;\
            window.pm = {{ getData: (callback) => callback(null, v.data) }};\
            try {{ page = Handlebars.compile(v.template, v.options)(v.data); }}\
            catch (e) {{ page = '<pre>' + Handlebars.escapeExpression('The template failed: ' + e.message) + '</pre>'; }}\
            document.open(); document.write(page); document.close(); }})()</script>"
        );
        Self {
            body: body.into_bytes(),
            content_type: "text/html; charset=utf-8".into(),
            scripts: true,
        }
    }

    pub fn policy(&self) -> &'static str {
        match self.scripts {
            true => SCRIPTS,
            false => NO_SCRIPTS,
        }
    }
}
