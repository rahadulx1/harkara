//! The request pipeline and the collection runner.

mod build;
pub mod load;
pub mod oauth2;
mod prepare;
mod runner;
mod scripts;

pub use build::{body_files, build, resolve, BuildError, Settings};
pub use harkara_script::Assertion;
pub use prepare::{items, Item, SelectError};
pub use runner::{run, send_item, Execution, RunEvent, RunOptions, RunSummary, ScriptError};

use harkara_http::{Client, CookieJar};
use harkara_script::{Sandbox, SandboxOptions};
use harkara_vars::Variables;
use std::sync::Arc;

/// What outlives a single request: connections, cookies, variables and the script sandbox.
pub struct Session {
    pub client: Client,
    pub cookies: Arc<CookieJar>,
    pub variables: Variables,
    pub settings: Settings,
    /// OAuth 2.0 tokens for requests that do not hold one themselves.
    pub tokens: Arc<oauth2::Tokens>,
    /// Who the tokens belong to, such as a collection. Others with the same settings cannot use them.
    pub token_owner: String,
    /// Domains whose cookies scripts may use through `pm.cookies.jar()`. `None` allows all.
    pub cookie_domains: Option<Vec<String>>,
    /// Whether scripts may use `pm.vault`.
    pub script_vault: bool,
    pub(crate) sandbox: Option<Sandbox>,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            client: Client::new(),
            cookies: Arc::default(),
            variables: Variables::default(),
            settings: Settings::default(),
            tokens: Arc::default(),
            token_owner: String::new(),
            cookie_domains: None,
            script_vault: false,
            sandbox: None,
        }
    }
}

impl Session {
    /// A session with its own variables and scripts that shares connections and cookies.
    pub fn sharing(client: Client, cookies: Arc<CookieJar>) -> Self {
        Self {
            client,
            cookies,
            ..Self::default()
        }
    }

    /// Throws away what scripts left behind, before another collection uses this session.
    pub fn renew_scripts(&mut self) {
        if self.sandbox.take().is_some() {
            let sandbox = Sandbox::new(SandboxOptions::default());
            // Starting takes a moment, so it happens before the next script needs it.
            sandbox.warm_up();
            self.sandbox = Some(sandbox);
        }
    }

    /// The sandbox starts with the first script, so unscripted requests do not pay for it.
    pub(crate) fn sandbox(&mut self) -> Sandbox {
        self.sandbox
            .get_or_insert_with(|| Sandbox::new(SandboxOptions::default()))
            .clone()
    }
}
