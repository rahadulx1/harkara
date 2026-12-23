//! The request pipeline and the collection runner.

mod build;
pub mod load;
pub mod oauth2;
mod prepare;
mod runner;
mod scripts;

pub use build::{build, resolve, BuildError, Settings};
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

    /// The sandbox starts with the first script, so unscripted requests do not pay for it.
    pub(crate) fn sandbox(&mut self) -> Sandbox {
        self.sandbox
            .get_or_insert_with(|| Sandbox::new(SandboxOptions::default()))
            .clone()
    }
}
