//! Declarative schema language for Unified DB: parse, print, lower to catalog tables,
//! introspect a live catalog, plan migrations and generate typed clients.
mod caps;
pub mod cli;
mod deps;
pub mod diagram;
pub mod diff;
pub mod generate;
mod ir;
pub mod logic;
mod lower;
pub mod lsp;
pub mod owned;
mod parse;
mod print;

pub use ir::*;
pub use lower::{data_type, introspect, lower};
pub use lsp::{format, format_at};
pub use parse::{MAX_SOURCE_BYTES, builtin, default_index_name, parse, parse_at, parse_file};
pub use print::print;

#[cfg(test)]
mod tests;
