//! Import and export of collections, environments and cURL commands.

pub mod code;
pub mod curl;
mod data;
pub mod docs;
mod environment;
mod import;
mod postman;
pub mod v3;

pub use curl::encode_component;
pub use data::parse_data;
pub use environment::{is_disabled, Environment};
pub use import::{import, Import};
pub use postman::{export_v21, import_collection, V21_SCHEMA};

/// Reads YAML 1.2, as Postman does. In the older version, `n` and `yes` were booleans.
fn yaml(text: &str) -> Result<serde_json::Value, serde_saphyr::Error> {
    let options = serde_saphyr::options! {
        strict_booleans: true,
        allow_numeric_underscores: false,
    };
    serde_saphyr::from_str_with_options(text, options)
}

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("the file is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("this is a Postman v1 collection; export it again as v2.1")]
    V1,
    #[error("the file is not a Postman, OpenAPI, Insomnia, HAR or WSDL file")]
    NotACollection,
}

/// What the user should know about an import. Reported data is still kept in the collection.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Report {
    pub requests: usize,
    pub folders: usize,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Warning {
    /// Collection, folder and request names joined with ` / `.
    pub path: String,
    pub message: String,
}
