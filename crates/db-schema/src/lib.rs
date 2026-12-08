//! Declarative schema language for Unified DB: parse, print, lower to catalog tables,
//! introspect a live catalog, plan migrations and generate typed clients.
pub mod diff;
pub mod generate;
mod ir;
pub mod logic;
mod lower;
pub mod lsp;
mod parse;
mod print;

pub use ir::*;
pub use lower::{data_type, introspect, lower};
pub use lsp::format;
pub use parse::{MAX_SOURCE_BYTES, default_index_name, parse};
pub use print::print;

#[cfg(test)]
mod tests;
