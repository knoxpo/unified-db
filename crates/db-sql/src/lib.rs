//! SQL is an adapter over the core transaction, never a separate engine.
//!
//! Supported: CREATE TABLE/INDEX, parameterized INSERT/UPDATE/DELETE, SELECT,
//! inner/left/right/full/cross joins with ON, USING or NATURAL, predicates,
//! grouping with ROLLUP/CUBE/GROUPING SETS,
//! COUNT/SUM/AVG/MIN/MAX,
//! ORDER BY, LIMIT/OFFSET, JSON/search/graph core functions, EXPLAIN,
//! column-only RETURNING, primary-key ON CONFLICT, CTEs including WITH RECURSIVE,
//! uncorrelated derived tables, IN/EXISTS/scalar subqueries (uncorrelated or
//! correlated with the directly enclosing query),
//! UNION [ALL]/INTERSECT/EXCEPT, DROP TABLE/INDEX/FUNCTION/PROCEDURE/TRIGGER,
//! ALTER TABLE column and name changes, and table-level GRANT/REVOKE.
//! Window functions (ROW_NUMBER, RANK, DENSE_RANK, NTILE, LAG, LEAD,
//! FIRST_VALUE, LAST_VALUE, NTH_VALUE, PERCENT_RANK, CUME_DIST and the
//! aggregates, with the default, a ROWS, GROUPS or RANGE frame, IGNORE NULLS,
//! inline or named in a WINDOW clause) are supported in select
//! lists and ORDER BY; in a grouped query they run over the groups.
//! CAST and `::` convert between INTEGER, TEXT, BOOLEAN, DOUBLE and DECIMAL,
//! between UUID and its canonical text, and between TIMESTAMP and INTEGER.
//! INTERVAL values move timestamps on the UTC calendar; DATE, TIME, VARCHAR(n)
//! and hex text for bytes are supported.
//! CASE, LIKE/ILIKE, SIMILAR TO, regular expressions, `||`, NOW() and common
//! text and numeric functions are supported.
//! LATERAL derived tables run once per row of the sources to their left.
//! Unsupported syntax is rejected explicitly, including dialect-specific DML
//! options.
//! AVG uses six additional decimal places and truncates toward zero.

mod bind;
mod ddl;
mod execute;
mod procedural;

use db_core::{Datum, Error, LabeledRow, Provenance, Relation, Result, Transaction, Value};
use serde::{Deserialize, Serialize};
use sqlparser::{
    ast::Statement,
    dialect::GenericDialect,
    keywords::Keyword,
    parser::Parser,
    tokenizer::{Token, Tokenizer},
};

pub use bind::compile_expression;

/// Classify retained compiler source at token boundaries, including RETURNS TRIGGER functions.
pub fn routine_kind(source: &str) -> Option<&'static str> {
    let tokens = Tokenizer::new(&GenericDialect {}, source).tokenize().ok()?;
    let words: Vec<_> = tokens
        .iter()
        .filter(|t| !matches!(t, Token::Whitespace(_)))
        .take(4)
        .collect();
    let word = |n: usize, expected: &str| matches!(words.get(n), Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(expected));
    if !word(0, "CREATE") {
        return None;
    }
    let n = if word(1, "OR") && word(2, "REPLACE") {
        3
    } else {
        1
    };
    if word(n, "FUNCTION") {
        Some("Function")
    } else if word(n, "PROCEDURE") {
        Some("Procedure")
    } else {
        None
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub affected: u64,
}

/// Internal results keep data, membership, and absence provenance.
#[derive(Debug, Clone, Default)]
pub struct LabeledResult {
    pub columns: Vec<String>,
    pub relation: Relation,
    pub affected: u64,
}

impl LabeledResult {
    fn affected(affected: u64) -> Self {
        Self {
            affected,
            ..Self::default()
        }
    }

    fn external(self) -> QueryResult {
        QueryResult {
            rows: self
                .relation
                .rows
                .into_iter()
                .map(|row| {
                    self.columns
                        .iter()
                        .map(|column| {
                            row.fields
                                .get(column)
                                .map_or(Value::Null, |datum| datum.value().clone())
                        })
                        .collect()
                })
                .collect(),
            columns: self.columns,
            affected: self.affected,
        }
    }
}

fn parse(sql: &str) -> Result<Statement> {
    parse_counted(sql).map(|(statement, _)| statement)
}

/// The statement and the highest parameter number it names.
fn parse_counted(sql: &str) -> Result<(Statement, usize)> {
    if sql.len() > 16 * 1024 * 1024 {
        return Err(Error::ResourceLimit("SQL request bytes".into()));
    }
    let mut tokens = Tokenizer::new(&GenericDialect {}, sql)
        .tokenize()
        .map_err(|_| Error::Validation("invalid SQL syntax".into()))?;
    let numbered = tokens
        .iter()
        .any(|token| matches!(token, Token::Placeholder(value) if value != "?"));
    let mut positional = 0;
    for token in &mut tokens {
        if let Token::Placeholder(value) = token
            && value == "?"
        {
            if numbered {
                return Err(Error::Validation(
                    "cannot mix numbered and question-mark parameters".into(),
                ));
            }
            positional += 1;
            *value = format!("${positional}");
        }
    }
    let highest = tokens
        .iter()
        .filter_map(|token| match token {
            Token::Placeholder(value) => value.strip_prefix('$')?.parse::<usize>().ok(),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    // Infix and postfix chains parse iteratively into a left-deep tree, so the parser's
    // recursion limit does not bound their depth, while binding and dropping the tree
    // recurse. Bound the tokens between separators at each parenthesis level instead.
    let mut runs = vec![0usize];
    for token in &tokens {
        match token {
            Token::Whitespace(_) => {}
            Token::LParen => runs.push(0),
            Token::RParen if runs.len() > 1 => {
                runs.pop();
            }
            Token::Comma | Token::SemiColon => {
                if let Some(run) = runs.last_mut() {
                    *run = 0;
                }
            }
            // Clause keywords end an expression too, so long statements stay unaffected.
            Token::Word(word)
                if word.quote_style.is_none()
                    && matches!(
                        word.keyword,
                        Keyword::SELECT
                            | Keyword::FROM
                            | Keyword::WHERE
                            | Keyword::GROUP
                            | Keyword::HAVING
                            | Keyword::ORDER
                            | Keyword::LIMIT
                            | Keyword::OFFSET
                            | Keyword::JOIN
                            | Keyword::ON
                            | Keyword::SET
                            | Keyword::VALUES
                            | Keyword::RETURNING
                            | Keyword::UNION
                            | Keyword::INTERSECT
                            | Keyword::EXCEPT
                            | Keyword::WHEN
                            | Keyword::THEN
                            | Keyword::ELSE
                            | Keyword::AS
                    ) =>
            {
                if let Some(run) = runs.last_mut() {
                    *run = 0;
                }
            }
            _ => {
                if let Some(run) = runs.last_mut() {
                    *run += 1;
                    if *run > 512 {
                        return Err(Error::ResourceLimit(
                            "SQL tokens in one unseparated expression".into(),
                        ));
                    }
                }
            }
        }
    }
    let mut parser = Parser::new(&GenericDialect {})
        .with_recursion_limit(64)
        .with_tokens(tokens);
    let mut statements = parser
        .parse_statements()
        .map_err(|_| Error::Validation("invalid SQL syntax".into()))?;
    if statements.len() != 1 {
        return Err(Error::Unsupported(
            "submit exactly one statement per operation".into(),
        ));
    }
    Ok((statements.remove(0), highest))
}

/// Execute one statement with a rollback boundary. Parameter indices are one-based `$1`,
/// `$2`, or positional `?`. Values remain labeled until the external result boundary.
pub fn execute(tx: &mut Transaction, sql: &str, params: &[Value]) -> Result<QueryResult> {
    let params: Vec<_> = params.iter().cloned().map(Datum::input).collect();
    execute_labeled(tx, sql, &params).map(LabeledResult::external)
}

/// For trusted adapters retaining values inside the server. Labels must not be discarded.
pub fn execute_labeled(tx: &mut Transaction, sql: &str, params: &[Datum]) -> Result<LabeledResult> {
    tx.statement(|tx| execute_in_scope(tx, sql, params))
}

/// Continue an existing statement/call without resetting its sticky control provenance.
pub fn execute_in_scope(
    tx: &mut Transaction,
    sql: &str,
    params: &[Datum],
) -> Result<LabeledResult> {
    let parsed = match PARSED.with(|cache| cache.borrow().get(sql).cloned()) {
        Some(parsed) => parsed,
        None => {
            if let Some(result) = procedural::try_execute(tx, sql)? {
                return Ok(result);
            }
            let parsed = std::rc::Rc::new(parse_counted(sql)?);
            if sql.len() <= PARSED_SQL_BYTES {
                PARSED.with(|cache| {
                    let mut cache = cache.borrow_mut();
                    // ponytail: full cache starts over; use LRU if statement sets churn.
                    if cache.len() >= PARSED_STATEMENTS {
                        cache.clear();
                    }
                    cache.insert(sql.to_owned(), parsed.clone());
                });
            }
            parsed
        }
    };
    let (statement, highest) = parsed.as_ref();
    // Execution appends internal values (subquery results, the outer row of a correlated
    // subquery) after the caller's parameters; a caller's number must never reach them.
    if *highest > params.len() {
        return Err(Error::Validation("missing prepared parameter".into()));
    }
    execute::run(tx, statement, params)
}

const PARSED_STATEMENTS: usize = 256;
const PARSED_SQL_BYTES: usize = 8 * 1024;
thread_local! {
    /// Parsed non-procedural statements by exact SQL text, per thread. Whether a text is
    /// procedural and how it parses depend on the text alone; names, types, grants and
    /// parameters are resolved on every execution, so a cached parse is never stale.
    static PARSED: std::cell::RefCell<std::collections::HashMap<String, std::rc::Rc<(Statement, usize)>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

fn singleton(
    fields: impl IntoIterator<Item = (String, Datum)>,
    provenance: Provenance,
) -> Relation {
    Relation {
        rows: vec![LabeledRow {
            fields: fields.into_iter().collect(),
            provenance,
        }],
        provenance,
    }
}

fn unsupported(detail: &str) -> Error {
    Error::Unsupported(detail.into())
}

#[cfg(test)]
mod tests;
