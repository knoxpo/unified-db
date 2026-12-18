//! Declarative schema language for Unified DB: parse, print, check and generate typed clients.
pub mod batch;
mod caps;
pub mod cluster;

mod deps;
pub mod diagram;
pub mod dialect;
pub mod generate;
mod ir;
pub mod logic;
pub mod lsp;
mod model;
pub mod owned;
mod parse;
mod print;
pub mod prisma;
pub mod raw_sql;
pub mod redis;

pub use ir::*;
pub use lsp::{format, format_at};
pub use model::*;
pub use parse::{MAX_SOURCE_BYTES, builtin, default_index_name, parse, parse_at, parse_file};
pub use print::{print, type_name};
pub use raw_sql::{RawKind, RawSql};

#[cfg(test)]
mod tests;
