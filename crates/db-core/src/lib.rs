//! Experimental single-node database. All adapters use the same transaction pipeline.
mod admin;
mod audit;
mod cast;
mod engine;
mod error;
mod expression;
mod json;
mod model;
mod object_storage;
mod routine;
mod scalar;
pub mod storage;
pub mod wire;

pub use admin::*;
pub use audit::{AuditPolicy, AuditQuery, MAX_AUDIT_READ};
pub use cast::cast_text;
pub use engine::*;
pub use error::*;
pub use expression::*;
pub use json::{json_contains, json_path, parse_json, validate_json_schema};
pub use model::*;
pub use object_storage::*;
pub use routine::*;

pub fn public_namespace() -> String {
    "public".into()
}
pub fn default_namespaces() -> std::collections::BTreeSet<String> {
    std::collections::BTreeSet::from([public_namespace()])
}
