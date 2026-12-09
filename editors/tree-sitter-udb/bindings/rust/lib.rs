//! This crate provides Udb language support for the [tree-sitter] parsing library.
//!
//! Typically, you will use the [`LANGUAGE`] constant to add this language to a
//! tree-sitter [`Parser`], and then use the parser to parse some code:
//!
//! ```
//! let code = "model User { id Int @id }";
//! let mut parser = tree_sitter::Parser::new();
//! let language = tree_sitter_udb::LANGUAGE;
//! parser
//!     .set_language(&language.into())
//!     .expect("Error loading Udb parser");
//! let tree = parser.parse(code, None).unwrap();
//! assert!(!tree.root_node().has_error());
//! ```
//!
//! [`Parser`]: https://docs.rs/tree-sitter/0.27.2/tree_sitter/struct.Parser.html
//! [tree-sitter]: https://tree-sitter.github.io/

use tree_sitter_language::LanguageFn;

unsafe extern "C" {
    fn tree_sitter_udb() -> *const ();
}

/// The tree-sitter [`LanguageFn`] for this grammar.
pub const LANGUAGE: LanguageFn = unsafe { LanguageFn::from_raw(tree_sitter_udb) };

/// The content of the [`node-types.json`] file for this grammar.
///
/// [`node-types.json`]: https://tree-sitter.github.io/tree-sitter/using-parsers/6-static-node-types
pub const NODE_TYPES: &str = include_str!("../../src/node-types.json");

/// The syntax highlighting query for this grammar.
pub const HIGHLIGHTS_QUERY: &str = include_str!("../../queries/highlights.scm");

#[cfg(test)]
mod tests {
    #[test]
    fn test_can_load_grammar() {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&super::LANGUAGE.into())
            .expect("Error loading Udb parser");
    }

    /// The grammar accepts what the schema parser accepts: the shipped schemas have no error nodes.
    #[test]
    fn parses_repository_schemas_without_errors() {
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&super::LANGUAGE.into()).unwrap();
        for path in [
            "../../crates/udb-schema/src/fixtures/shop.udb",
            "../../fuzz/corpus/schema/seed-blog",
        ] {
            let source = std::fs::read_to_string(path).unwrap();
            let tree = parser.parse(&source, None).unwrap();
            assert!(!tree.root_node().has_error(), "{path}");
        }
        let broken = parser.parse("model X { id Int @id @@ }", None).unwrap();
        assert!(broken.root_node().has_error());
    }
}
