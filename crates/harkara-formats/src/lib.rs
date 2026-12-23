//! Import and export of collections, environments and cURL commands.

pub mod curl;
mod data;
mod environment;
mod postman;

pub use data::parse_data;
pub use environment::Environment;
pub use postman::{export_v21, import_collection, V21_SCHEMA};

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("the file is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("this is a Postman v1 collection; export it again as v2.1")]
    V1,
    #[error("the file is not a Postman collection or environment")]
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
