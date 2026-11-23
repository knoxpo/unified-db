use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use db_core::{BinaryOp, Datum, Error, Expr, Result, Table, Transaction, Value};
use sqlparser::ast::{
    self, BinaryOperator, FunctionArg, FunctionArgExpr, FunctionArguments, Ident, ObjectName,
    ObjectNamePart, UnaryOperator,
};

use crate::unsupported;

/// One executed uncorrelated subquery. Its values live at the end of the statement's
/// parameter list, so they keep their provenance like any other parameter.
pub(crate) struct Precomputed {
    pub columns: usize,
    /// Parameter indexes of the single column's values; empty unless `columns == 1`.
    pub values: std::ops::Range<usize>,
    /// Parameter index of a boolean: whether the subquery returned any row.
    pub exists: usize,
    /// Parameter index of a NULL carrying the subquery's provenance.
    pub null: usize,
}

/// How a subquery met during binding is answered.
pub(crate) enum Resolved {
    /// Uncorrelated: executed once for the statement.
    Constant(Precomputed),
    /// Correlated: references the enclosing query's row, so it runs once per row.
    /// `outer` names the enclosing fields it reads.
    PerRow { columns: usize, outer: Vec<String> },
}

/// Resolved subqueries keyed by their SQL text: within one statement and snapshot,
/// identical uncorrelated text has one result.
pub(crate) type Subqueries = BTreeMap<String, Resolved>;

pub(crate) enum SubqueryKind {
    Exists {
        negated: bool,
    },
    Scalar,
    /// `like` turns the membership test into `LIKE ANY`: its escape (empty text for
    /// none) and whether it ignores case.
    In {
        value: Expr,
        negated: bool,
        like: Option<(Box<Expr>, bool)>,
    },
}

/// One use of a correlated subquery. The executor runs `query` for every outer row and
/// stores the use's value on that row under `column`.
pub(crate) struct Correlated {
    pub column: String,
    pub query: ast::Query,
    pub kind: SubqueryKind,
    /// The enclosing query's fields the subquery reads.
    pub outer: Vec<String>,
}

/// The enclosing query's row as seen from a correlated subquery: its readable field
/// values are appended to the parameters starting at `base`, in `scope.fields` order.
pub(crate) struct Outer {
    pub scope: Scope,
    pub base: usize,
    /// Bind only, to learn the subquery's shape and whether it is correlated.
    pub probe: bool,
    pub used: Cell<bool>,
    /// Positions in `scope.fields` the subquery referenced while binding.
    pub fields: std::cell::RefCell<BTreeSet<usize>>,
    /// The row enclosing that one, whose values sit earlier in the same parameters.
    pub parent: Option<std::rc::Rc<Outer>>,
}

impl Outer {
    /// Whether this row or one enclosing it is only being bound, so has no values.
    pub fn probing(&self) -> bool {
        self.probe || self.parent.as_ref().is_some_and(|parent| parent.probing())
    }
}

/// The expression a subquery use stands for, given its executed result.
pub(crate) fn subquery_value(kind: &SubqueryKind, result: &Precomputed) -> Result<Expr> {
    let negate = |expression: Expr, negated: bool| {
        if negated {
            Expr::Not(Box::new(expression))
        } else {
            expression
        }
    };
    match kind {
        SubqueryKind::Exists { negated } => Ok(negate(Expr::Param(result.exists), *negated)),
        SubqueryKind::Scalar => match result.values.len() {
            0 => Ok(Expr::Param(result.null)),
            1 => Ok(Expr::Param(result.values.start)),
            _ => Err(Error::Validation(
                "scalar subquery returned more than one row".into(),
            )),
        },
        // ponytail: lowered to the bounded IN-list form, so at most 1,024 values;
        // join against a derived table for larger sets (hash join).
        // An empty result is false for every row and keeps the subquery's label.
        // The rows are the patterns; none is false for every row, under the subquery's label.
        SubqueryKind::In {
            value,
            negated,
            like: Some((escape, insensitive)),
        } => {
            if result.values.len() > 64 {
                return Err(Error::ResourceLimit("LIKE ANY patterns".into()));
            }
            if result.values.is_empty() {
                return Ok(Expr::Param(result.exists));
            }
            let mut args = vec![
                value.clone(),
                (**escape).clone(),
                Expr::Literal(Value::Bool(*negated)),
                Expr::Literal(Value::Bool(*insensitive)),
            ];
            args.extend(result.values.clone().map(Expr::Param));
            Ok(Expr::Call {
                name: "LIKE_ANY".into(),
                args,
            })
        }
        SubqueryKind::In {
            value,
            negated,
            like: None,
        } => membership(
            value.clone(),
            result.values.clone().map(Expr::Param).collect(),
            result.values.len(),
            *negated,
            Expr::Param(result.exists),
        ),
    }
}

/// `value IN (items)`, lowered to a balanced OR of equalities.
fn membership(
    value: Expr,
    items: Vec<Expr>,
    count: usize,
    negated: bool,
    empty: Expr,
) -> Result<Expr> {
    if count > 1024 || expression_bytes(&value).saturating_mul(count) > 16 * 1024 * 1024 {
        return Err(Error::ResourceLimit(
            "IN list elements or expanded expression bytes".into(),
        ));
    }
    let mut conditions: Vec<Expr> = items
        .into_iter()
        .map(|item| Expr::Binary {
            left: Box::new(value.clone()),
            op: BinaryOp::Eq,
            right: Box::new(item),
        })
        .collect();
    // Keep lowering depth logarithmic; parser depth limits do not bound list length.
    while conditions.len() > 1 {
        let mut next = Vec::with_capacity(conditions.len().div_ceil(2));
        let mut items = conditions.into_iter();
        while let Some(left) = items.next() {
            next.push(if let Some(right) = items.next() {
                Expr::Binary {
                    left: Box::new(left),
                    op: BinaryOp::Or,
                    right: Box::new(right),
                }
            } else {
                left
            });
        }
        conditions = next;
    }
    let result = conditions.pop().unwrap_or(empty);
    Ok(if negated {
        Expr::Not(Box::new(result))
    } else {
        result
    })
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Scope {
    pub fields: Vec<String>,
    names: BTreeMap<String, Option<String>>,
    origins: BTreeMap<String, (String, String)>,
    qualifiers: BTreeMap<String, String>,
    /// Join columns named by USING: reachable when qualified, left out of `*`.
    hidden: BTreeSet<String>,
}

impl Scope {
    pub fn reject_file_ordering(&self, expression: &Expr, tx: &Transaction) -> Result<()> {
        if let Expr::Column(name) = expression
            && let Some((table, column)) = self.origins.get(name)
            && tx.readable_table(table)?.columns.iter().any(|field| {
                field.name == *column
                    && matches!(field.data_type, db_core::DataType::ObjectStorage { .. })
            })
        {
            return Err(unsupported("ordering object-storage files"));
        }
        Ok(())
    }
    pub fn table(table: &Table, alias: &str) -> Self {
        let mut scope = Self::derived(
            alias,
            table.columns.iter().map(|column| column.name.clone()),
        );
        for column in &table.columns {
            scope.origins.insert(
                format!("{alias}.{}", column.name),
                (table.name.clone(), column.name.clone()),
            );
        }
        scope
    }

    pub fn derived(alias: &str, columns: impl IntoIterator<Item = String>) -> Self {
        let mut scope = Self::default();
        scope.qualifiers.insert(alias.into(), alias.into());
        for column in columns {
            let qualified = format!("{alias}.{column}");
            scope.fields.push(qualified.clone());
            scope.names.insert(column, Some(qualified.clone()));
            scope
                .names
                .insert(qualified.clone(), Some(qualified.clone()));
        }
        scope
    }

    pub fn merge(&self, other: &Self) -> Result<Self> {
        if self.fields.iter().any(|name| other.fields.contains(name)) {
            return Err(Error::Validation("duplicate table alias".into()));
        }
        let mut merged = self.clone();
        merged.fields.extend(other.fields.clone());
        for (name, column) in &other.names {
            if merged.names.contains_key(name) {
                merged.names.insert(name.clone(), None);
            } else {
                merged.names.insert(name.clone(), column.clone());
            }
        }
        merged.origins.extend(other.origins.clone());
        merged.qualifiers.extend(other.qualifiers.clone());
        merged.hidden.extend(other.hidden.clone());
        Ok(merged)
    }

    /// `USING (column)`: the unqualified name now means the single merged field `column`,
    /// listed before the other fields, and `*` omits the two columns it merges.
    pub fn merge_using(&mut self, column: &str, sides: [&str; 2]) {
        for side in sides {
            if side != column {
                self.hidden.insert(side.into());
            }
        }
        if !self.fields.iter().any(|field| field == column) {
            self.fields.insert(0, column.into());
        }
        self.names.insert(column.into(), Some(column.into()));
    }

    /// Every name a column can be referred to by without a qualifier.
    pub fn unqualified(&self) -> impl Iterator<Item = &str> {
        self.names
            .keys()
            .map(String::as_str)
            .filter(|name| !name.contains('.'))
    }

    pub fn hidden(&self, field: &str) -> bool {
        self.hidden.contains(field)
    }

    pub fn raw(columns: impl IntoIterator<Item = String>) -> Self {
        let fields: Vec<_> = columns.into_iter().collect();
        Self {
            names: fields
                .iter()
                .map(|name| (name.clone(), Some(name.clone())))
                .collect(),
            fields,
            origins: BTreeMap::new(),
            qualifiers: BTreeMap::new(),
            hidden: BTreeSet::new(),
        }
    }

    pub fn add_qualifier(&mut self, qualifier: &str, alias: &str) {
        self.qualifiers.insert(qualifier.into(), alias.into());
        let prefix = format!("{alias}.");
        for field in &self.fields {
            if let Some(column) = field.strip_prefix(&prefix) {
                self.names
                    .insert(format!("{qualifier}.{column}"), Some(field.clone()));
            }
        }
    }

    pub fn qualifier(&self, name: &str) -> Result<&str> {
        self.qualifiers
            .get(name)
            .map(String::as_str)
            .ok_or_else(|| Error::Validation("unknown wildcard qualifier".into()))
    }

    pub fn resolve(&self, name: &str, tx: Option<&Transaction>) -> Result<String> {
        let resolved = self
            .names
            .get(name)
            .ok_or_else(|| Error::Validation("unknown column".into()))?
            .clone()
            .ok_or_else(|| Error::Validation("ambiguous column".into()))?;
        if let (Some(tx), Some((table, column))) = (tx, self.origins.get(&resolved)) {
            tx.check_field(table, column)?;
        }
        Ok(resolved)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Aggregate {
    pub name: String,
    pub kind: String,
    pub argument: Option<Expr>,
    pub distinct: bool,
}

/// One window function call. The executor computes it per row after filtering and stores
/// the value on the row under `column`.
pub(crate) struct Window {
    pub column: String,
    /// ROW_NUMBER, RANK, DENSE_RANK, LAG, LEAD, or an aggregate name.
    pub kind: String,
    pub argument: Option<Expr>,
    /// LAG and LEAD: how many rows away, and what to return when no row is there.
    pub offset: usize,
    pub default: Option<Expr>,
    /// `ROWS` frame of an aggregate as row offsets from the current row, both inclusive;
    /// `None` on a side is unbounded. Without a frame the SQL default applies.
    pub frame: Option<(Option<i64>, Option<i64>)>,
    /// What the frame offsets count: rows, or peer groups; RANGE has no offsets.
    pub units: ast::WindowFrameUnits,
    /// LAG, LEAD and the value functions: rows whose argument is NULL are not counted.
    pub ignore_nulls: bool,
    pub partition: Vec<Expr>,
    /// Expression, descending, NULLs first.
    pub order: Vec<(Expr, bool, bool)>,
}

pub(crate) struct Binder<'a> {
    pub scope: &'a Scope,
    pub tx: Option<&'a Transaction>,
    pub params: &'a [Datum],
    pub aggregates: Vec<Aggregate>,
    pub next_parameter: usize,
    pub allow_aggregates: bool,
    /// Window functions are accepted only in a select list and its ORDER BY.
    pub allow_windows: bool,
    pub windows: Vec<Window>,
    /// The query's `WINDOW name AS (...)` definitions.
    pub named: &'a [ast::NamedWindowDefinition],
    pub raw_columns: bool,
    /// Precomputed uncorrelated subqueries; `None` where subquery expressions are rejected.
    pub subqueries: Option<&'a Subqueries>,
    /// Subqueries met during binding that still have to be executed.
    pub missing: Vec<ast::Query>,
    /// Text of the missing ones that must return exactly one column.
    pub single: BTreeSet<String>,
    /// Enclosing row a correlated subquery may reference; unknown columns resolve there.
    pub outer: Option<&'a Outer>,
    /// Correlated subquery uses met during binding, in the order they must be computed.
    pub correlated: Vec<Correlated>,
    depth: usize,
}

impl<'a> Binder<'a> {
    pub fn new(scope: &'a Scope, tx: Option<&'a Transaction>, params: &'a [Datum]) -> Self {
        Self {
            scope,
            tx,
            params,
            aggregates: vec![],
            next_parameter: 0,
            allow_aggregates: false,
            allow_windows: false,
            windows: vec![],
            named: &[],
            raw_columns: false,
            subqueries: None,
            missing: vec![],
            single: BTreeSet::new(),
            outer: None,
            correlated: vec![],
            depth: 0,
        }
    }

    fn subquery(&mut self, query: &ast::Query, kind: SubqueryKind) -> Result<Expr> {
        let Some(subqueries) = self.subqueries else {
            return Err(unsupported(
                "subquery expression here; supported in SELECT, UPDATE and DELETE clauses other than JOIN ... ON",
            ));
        };
        let columns = match subqueries.get(&query.to_string()) {
            None => {
                if !matches!(kind, SubqueryKind::Exists { .. }) {
                    self.single.insert(query.to_string());
                }
                self.missing.push(query.clone());
                return Ok(Expr::Literal(Value::Null));
            }
            Some(Resolved::Constant(result)) => result.columns,
            Some(Resolved::PerRow { columns, .. }) => *columns,
        };
        match kind {
            SubqueryKind::In { .. } if columns != 1 => {
                return Err(Error::Validation(
                    "IN subquery must return one column".into(),
                ));
            }
            SubqueryKind::Scalar if columns != 1 => {
                return Err(Error::Validation(
                    "scalar subquery must return one column".into(),
                ));
            }
            _ => {}
        }
        match &subqueries[&query.to_string()] {
            Resolved::Constant(result) => subquery_value(&kind, result),
            Resolved::PerRow { outer, .. } => {
                let column = format!("__subquery_{}", self.correlated.len());
                self.correlated.push(Correlated {
                    column: column.clone(),
                    query: query.clone(),
                    kind,
                    outer: outer.clone(),
                });
                Ok(Expr::Column(column))
            }
        }
    }

    pub fn bind(&mut self, expression: &ast::Expr) -> Result<Expr> {
        // Evaluation stops at 64 nested expressions, so a deeper tree could never run;
        // refuse it before recursing through it.
        if self.depth >= 64 {
            return Err(Error::ResourceLimit("SQL expression nesting".into()));
        }
        self.depth += 1;
        let bound = self.bind_inner(expression);
        self.depth -= 1;
        bound
    }

    fn bind_inner(&mut self, expression: &ast::Expr) -> Result<Expr> {
        match expression {
            ast::Expr::Identifier(name) => {
                if !self.raw_columns && name.value.contains('.') {
                    return Err(unsupported("dots inside column identifiers"));
                }
                self.column(&ident(name))
            }
            ast::Expr::CompoundIdentifier(parts) if (2..=3).contains(&parts.len()) => {
                if !self.raw_columns && parts.iter().any(|part| part.value.contains('.')) {
                    return Err(unsupported("dots inside column identifiers"));
                }
                let mut names = parts.iter().map(ident).collect::<Vec<_>>();
                if self.raw_columns && matches!(names[0].as_str(), "new" | "old") {
                    names[0] = names[0].to_uppercase();
                }
                self.column(&names.join("."))
            }
            ast::Expr::Nested(expr) => self.bind(expr),
            ast::Expr::Value(value) => match &value.value {
                ast::Value::Placeholder(name) => {
                    let index = if name == "?" {
                        let index = self.next_parameter;
                        self.next_parameter += 1;
                        index
                    } else {
                        name.strip_prefix('$')
                            .and_then(|s| s.parse::<usize>().ok())
                            .and_then(|index| index.checked_sub(1))
                            .ok_or_else(|| unsupported("parameters must be positional ? or $1"))?
                    };
                    if index >= self.params.len() {
                        return Err(Error::Validation("missing prepared parameter".into()));
                    }
                    Ok(Expr::Param(index))
                }
                _ => Ok(Expr::Literal(literal(&value.value)?)),
            },
            ast::Expr::BinaryOp {
                left,
                op: op @ (BinaryOperator::Modulo | BinaryOperator::StringConcat),
                right,
            } => Ok(Expr::Call {
                name: if *op == BinaryOperator::Modulo {
                    "MOD"
                } else {
                    "TEXT_CONCAT"
                }
                .into(),
                args: vec![self.bind(left)?, self.bind(right)?],
            }),
            ast::Expr::IsNull(expr) => Ok(Expr::IsNull(Box::new(self.bind(expr)?))),
            ast::Expr::IsNotNull(expr) => Ok(Expr::Not(Box::new(Expr::IsNull(Box::new(
                self.bind(expr)?,
            ))))),
            ast::Expr::IsTrue(expr)
            | ast::Expr::IsNotTrue(expr)
            | ast::Expr::IsFalse(expr)
            | ast::Expr::IsNotFalse(expr) => {
                let expected = matches!(expression, ast::Expr::IsTrue(_) | ast::Expr::IsNotTrue(_));
                let value = Expr::Call {
                    name: "COALESCE".into(),
                    args: vec![
                        Expr::Binary {
                            left: Box::new(self.bind(expr)?),
                            op: BinaryOp::Eq,
                            right: Box::new(Expr::Literal(Value::Bool(expected))),
                        },
                        Expr::Literal(Value::Bool(false)),
                    ],
                };
                Ok(
                    if matches!(
                        expression,
                        ast::Expr::IsNotTrue(_) | ast::Expr::IsNotFalse(_)
                    ) {
                        Expr::Not(Box::new(value))
                    } else {
                        value
                    },
                )
            }
            ast::Expr::Between {
                expr,
                negated,
                low,
                high,
            } => {
                let value = self.bind(expr)?;
                let between = Expr::Binary {
                    left: Box::new(Expr::Binary {
                        left: Box::new(value.clone()),
                        op: BinaryOp::Ge,
                        right: Box::new(self.bind(low)?),
                    }),
                    op: BinaryOp::And,
                    right: Box::new(Expr::Binary {
                        left: Box::new(value),
                        op: BinaryOp::Le,
                        right: Box::new(self.bind(high)?),
                    }),
                };
                Ok(if *negated {
                    Expr::Not(Box::new(between))
                } else {
                    between
                })
            }
            ast::Expr::InList {
                expr,
                list,
                negated,
            } => {
                let value = self.bind(expr)?;
                let mut items = Vec::with_capacity(list.len().min(1024));
                if list.len() <= 1024 {
                    for item in list {
                        items.push(self.bind(item)?);
                    }
                }
                membership(
                    value,
                    items,
                    list.len(),
                    *negated,
                    Expr::Literal(Value::Bool(false)),
                )
            }
            ast::Expr::InSubquery {
                expr,
                subquery,
                negated,
            } => {
                let value = self.bind(expr)?;
                let negated = *negated;
                self.subquery(
                    subquery,
                    SubqueryKind::In {
                        value,
                        negated,
                        like: None,
                    },
                )
            }
            ast::Expr::Exists { subquery, negated } => {
                self.subquery(subquery, SubqueryKind::Exists { negated: *negated })
            }
            ast::Expr::Subquery(subquery) => self.subquery(subquery, SubqueryKind::Scalar),
            ast::Expr::Function(function) => self.function(function),
            // Regular expression operators are bound with the other pattern forms.
            ast::Expr::BinaryOp {
                op:
                    BinaryOperator::PGRegexMatch
                    | BinaryOperator::PGRegexIMatch
                    | BinaryOperator::PGRegexNotMatch
                    | BinaryOperator::PGRegexNotIMatch,
                ..
            } => self.bind_form(expression),
            ast::Expr::BinaryOp { left, op, right } => Ok(Expr::Binary {
                left: Box::new(self.bind(left)?),
                op: binary(op)?,
                right: Box::new(self.bind(right)?),
            }),
            ast::Expr::UnaryOp {
                op: UnaryOperator::Not,
                expr,
            } => Ok(Expr::Not(Box::new(self.bind(expr)?))),
            ast::Expr::UnaryOp {
                op: UnaryOperator::Plus,
                expr,
            } => self.bind(expr),
            ast::Expr::UnaryOp {
                op: UnaryOperator::Minus,
                expr,
            } => {
                if let ast::Expr::Value(value) = expr.as_ref()
                    && let ast::Value::Number(number, _) = &value.value
                {
                    return Ok(Expr::Literal(number_literal(&format!("-{number}"))?));
                }
                Ok(Expr::Binary {
                    left: Box::new(Expr::Literal(Value::Int(0))),
                    op: BinaryOp::Sub,
                    right: Box::new(self.bind(expr)?),
                })
            }
            _ => self.bind_form(expression),
        }
    }

    /// Conditional, pattern and text forms. Kept out of `bind_inner` so that function's
    /// stack frame, paid once per nesting level, stays small.
    #[inline(never)]
    fn bind_form(&mut self, expression: &ast::Expr) -> Result<Expr> {
        match expression {
            ast::Expr::Cast {
                kind,
                expr,
                data_type,
                format: None,
                ..
            } => {
                // TRY_CAST and SAFE_CAST give NULL where the conversion itself fails.
                let name = match kind {
                    ast::CastKind::Cast | ast::CastKind::DoubleColon => "CAST",
                    ast::CastKind::TryCast | ast::CastKind::SafeCast => "TRY_CAST",
                };
                // DECIMAL without precision keeps the digits the value has.
                if matches!(
                    data_type,
                    ast::DataType::Decimal(ast::ExactNumberInfo::None)
                        | ast::DataType::Numeric(ast::ExactNumberInfo::None)
                        | ast::DataType::Dec(ast::ExactNumberInfo::None)
                ) {
                    return Ok(Expr::Call {
                        name: name.into(),
                        args: vec![
                            self.bind(expr)?,
                            Expr::Literal(Value::Text("NUMERIC".into())),
                        ],
                    });
                }
                if name == "CAST" && matches!(data_type, ast::DataType::JSON | ast::DataType::JSONB)
                {
                    return Ok(Expr::Call {
                        name: "JSON_PARSE".into(),
                        args: vec![self.bind(expr)?],
                    });
                }
                let target = crate::ddl::data_type(data_type)?;
                if !matches!(
                    target,
                    db_core::DataType::Int
                        | db_core::DataType::Text
                        | db_core::DataType::Bool
                        | db_core::DataType::Float
                        | db_core::DataType::Decimal { .. }
                        | db_core::DataType::Uuid
                        | db_core::DataType::Timestamp
                        | db_core::DataType::Interval
                        | db_core::DataType::Date
                        | db_core::DataType::Time
                        | db_core::DataType::Bytes
                        | db_core::DataType::Domain { .. }
                ) {
                    return Err(unsupported(
                        "CAST to this type; INTEGER, TEXT, BOOLEAN, DOUBLE, DECIMAL, UUID, TIMESTAMP and JSON are supported",
                    ));
                }
                let target = serde_json::to_string(&target)
                    .map_err(|_| Error::Validation("cast target".into()))?;
                Ok(Expr::Call {
                    name: name.into(),
                    args: vec![self.bind(expr)?, Expr::Literal(Value::Text(target))],
                })
            }
            ast::Expr::SimilarTo {
                negated,
                expr,
                pattern,
                escape_char,
            } => {
                let mut args = vec![self.bind(expr)?, self.bind(pattern)?];
                if let Some(escape) = escape_char {
                    args.push(self.bind(escape)?);
                }
                let call = Expr::Call {
                    name: "SIMILAR".into(),
                    args,
                };
                Ok(if *negated {
                    Expr::Not(Box::new(call))
                } else {
                    call
                })
            }
            // `text ~ pattern` and its case-insensitive and negated forms.
            ast::Expr::BinaryOp {
                left,
                op:
                    op @ (BinaryOperator::PGRegexMatch
                    | BinaryOperator::PGRegexIMatch
                    | BinaryOperator::PGRegexNotMatch
                    | BinaryOperator::PGRegexNotIMatch),
                right,
            } => {
                let mut args = vec![self.bind(left)?, self.bind(right)?];
                if matches!(
                    op,
                    BinaryOperator::PGRegexIMatch | BinaryOperator::PGRegexNotIMatch
                ) {
                    args.push(Expr::Literal(Value::Text("i".into())));
                }
                let call = Expr::Call {
                    name: "REGEXP_LIKE".into(),
                    args,
                };
                Ok(
                    if matches!(
                        op,
                        BinaryOperator::PGRegexNotMatch | BinaryOperator::PGRegexNotIMatch
                    ) {
                        Expr::Not(Box::new(call))
                    } else {
                        call
                    },
                )
            }
            // `INTERVAL '2 days'` and `INTERVAL '2' DAY` are the cast of that text.
            ast::Expr::Interval(ast::Interval {
                value,
                leading_field,
                leading_precision: None,
                last_field: None,
                fractional_seconds_precision: None,
            }) => {
                let ast::Expr::Value(literal) = value.as_ref() else {
                    return Err(unsupported("INTERVAL of an expression; cast text instead"));
                };
                let ast::Value::SingleQuotedString(text) = &literal.value else {
                    return Err(unsupported("INTERVAL literal form"));
                };
                let text = match leading_field {
                    Some(field) => format!("{text} {field}"),
                    None => text.clone(),
                };
                let target = serde_json::to_string(&db_core::DataType::Interval)
                    .map_err(|_| Error::Validation("cast target".into()))?;
                Ok(Expr::Call {
                    name: "CAST".into(),
                    args: vec![
                        Expr::Literal(Value::Text(text)),
                        Expr::Literal(Value::Text(target)),
                    ],
                })
            }
            ast::Expr::Extract { field, expr, .. } => Ok(Expr::Call {
                name: "EXTRACT".into(),
                args: vec![
                    Expr::Literal(Value::Text(field.to_string())),
                    self.bind(expr)?,
                ],
            }),
            // `TIMESTAMP '...'` is the cast of that text, checked when it is evaluated.
            ast::Expr::TypedString(value)
                if matches!(
                    value.data_type,
                    ast::DataType::Timestamp(None, _)
                        | ast::DataType::Date
                        | ast::DataType::Time(None, ast::TimezoneInfo::None)
                ) =>
            {
                let ast::Value::SingleQuotedString(text) = &value.value.value else {
                    return Err(unsupported("TIMESTAMP typed literal"));
                };
                let target = serde_json::to_string(&crate::ddl::data_type(&value.data_type)?)
                    .map_err(|_| Error::Validation("cast target".into()))?;
                Ok(Expr::Call {
                    name: "CAST".into(),
                    args: vec![
                        Expr::Literal(Value::Text(text.clone())),
                        Expr::Literal(Value::Text(target)),
                    ],
                })
            }
            ast::Expr::TypedString(value)
                if matches!(value.data_type, ast::DataType::JSON | ast::DataType::JSONB) =>
            {
                let ast::Value::SingleQuotedString(text) = &value.value.value else {
                    return Err(unsupported("JSON typed literal"));
                };
                let json = db_core::parse_json(text)?;
                Ok(Expr::Literal(Value::Json(json)))
            }
            ast::Expr::Case {
                operand,
                conditions,
                else_result,
                ..
            } => {
                if conditions.len() > 64 {
                    return Err(Error::ResourceLimit("CASE branches".into()));
                }
                let operand = operand.as_ref().map(|expr| self.bind(expr)).transpose()?;
                let mut args = Vec::with_capacity(conditions.len() * 2 + 1);
                for branch in conditions {
                    let condition = self.bind(&branch.condition)?;
                    // `CASE x WHEN v` tests `x = v`.
                    args.push(match &operand {
                        Some(operand) => Expr::eq(operand.clone(), condition),
                        None => condition,
                    });
                    args.push(self.bind(&branch.result)?);
                }
                args.push(match else_result {
                    Some(expr) => self.bind(expr)?,
                    None => Expr::Literal(Value::Null),
                });
                Ok(Expr::Call {
                    name: "CASE".into(),
                    args,
                })
            }
            ast::Expr::Like {
                negated,
                any,
                expr,
                pattern,
                escape_char,
            }
            | ast::Expr::ILike {
                negated,
                any,
                expr,
                pattern,
                escape_char,
            } => {
                // LIKE ANY over a written list is true when any one pattern matches (or,
                // negated, when any one does not), with the NULL rules of OR.
                let patterns: &[ast::Expr] = match (any, pattern.as_ref()) {
                    (false, _) => std::slice::from_ref(pattern.as_ref()),
                    (true, ast::Expr::Tuple(list)) => list,
                    (true, ast::Expr::Nested(inner)) => match inner.as_ref() {
                        ast::Expr::Tuple(list) => list,
                        ast::Expr::Array(array) => &array.elem,
                        _ => std::slice::from_ref(inner.as_ref()),
                    },
                    (true, ast::Expr::Array(array)) => &array.elem,
                    (true, subquery @ ast::Expr::Subquery(_)) => std::slice::from_ref(subquery),
                    (true, _) => return Err(unsupported("LIKE ANY of anything but a list")),
                };
                if patterns.len() > 64 {
                    return Err(Error::ResourceLimit("LIKE ANY patterns".into()));
                }
                let insensitive = matches!(expression, ast::Expr::ILike { .. });
                let operand = self.bind(expr)?;
                // A subquery standing alone is the patterns; inside a list it is one.
                if let (true, [ast::Expr::Subquery(subquery)]) = (*any, patterns)
                    && !matches!(pattern.as_ref(), ast::Expr::Array(_) | ast::Expr::Tuple(_))
                    && !matches!(pattern.as_ref(), ast::Expr::Nested(inner) if !matches!(inner.as_ref(), ast::Expr::Subquery(_)))
                {
                    let escape = match escape_char {
                        Some(escape) => self.bind(escape)?,
                        None => Expr::Literal(Value::Text(String::new())),
                    };
                    return self.subquery(
                        subquery,
                        SubqueryKind::In {
                            value: operand,
                            negated: *negated,
                            like: Some((Box::new(escape), insensitive)),
                        },
                    );
                }
                if !*any {
                    let mut args = vec![operand, self.bind(pattern)?];
                    if let Some(escape) = escape_char {
                        args.push(self.bind(escape)?);
                    }
                    let call = Expr::Call {
                        name: if insensitive { "ILIKE" } else { "LIKE" }.into(),
                        args,
                    };
                    return Ok(if *negated {
                        Expr::Not(Box::new(call))
                    } else {
                        call
                    });
                }
                // One call binds the operand once however many patterns there are; empty
                // text stands for no escape character.
                let mut args = vec![
                    operand,
                    match escape_char {
                        Some(escape) => self.bind(escape)?,
                        None => Expr::Literal(Value::Text(String::new())),
                    },
                    Expr::Literal(Value::Bool(*negated)),
                    Expr::Literal(Value::Bool(insensitive)),
                ];
                for pattern in patterns {
                    args.push(self.bind(pattern)?);
                }
                Ok(Expr::Call {
                    name: "LIKE_ANY".into(),
                    args,
                })
            }
            // The wall clock of a fixed offset from UTC, as a timestamp.
            ast::Expr::AtTimeZone {
                timestamp,
                time_zone,
            } => Ok(Expr::Call {
                name: "AT_TIME_ZONE".into(),
                args: vec![self.bind(timestamp)?, self.bind(time_zone)?],
            }),
            ast::Expr::Substring {
                expr,
                substring_from,
                substring_for,
                ..
            } => {
                let mut args = vec![
                    self.bind(expr)?,
                    match substring_from {
                        Some(start) => self.bind(start)?,
                        None => Expr::Literal(Value::Int(1)),
                    },
                ];
                if let Some(length) = substring_for {
                    args.push(self.bind(length)?);
                }
                Ok(Expr::Call {
                    name: "SUBSTRING".into(),
                    args,
                })
            }
            ast::Expr::Trim {
                trim_where,
                trim_what,
                expr,
                trim_characters,
            } => {
                let mut args = vec![self.bind(expr)?];
                match (trim_what.as_deref(), trim_characters.as_deref()) {
                    (None, None) => {}
                    (Some(set), None) | (None, Some([set])) => args.push(self.bind(set)?),
                    _ => return Err(unsupported("TRIM argument form")),
                }
                Ok(Expr::Call {
                    name: match trim_where {
                        None | Some(ast::TrimWhereField::Both) => "TRIM",
                        Some(ast::TrimWhereField::Leading) => "LTRIM",
                        Some(ast::TrimWhereField::Trailing) => "RTRIM",
                    }
                    .into(),
                    args,
                })
            }
            ast::Expr::Position { expr, r#in } => Ok(Expr::Call {
                name: "POSITION".into(),
                args: vec![self.bind(expr)?, self.bind(r#in)?],
            }),
            ast::Expr::Ceil {
                expr,
                field: ast::CeilFloorKind::DateTimeField(ast::DateTimeField::NoDateTime),
            }
            | ast::Expr::Floor {
                expr,
                field: ast::CeilFloorKind::DateTimeField(ast::DateTimeField::NoDateTime),
            } => Ok(Expr::Call {
                name: if matches!(expression, ast::Expr::Ceil { .. }) {
                    "CEIL"
                } else {
                    "FLOOR"
                }
                .into(),
                args: vec![self.bind(expr)?],
            }),
            _ => Err(unsupported("SQL expression")),
        }
    }

    fn column(&self, name: &str) -> Result<Expr> {
        let unknown = |result: &Result<String>| matches!(result, Err(Error::Validation(reason)) if reason == "unknown column");
        let mut resolved = self.scope.resolve(name, self.tx);
        if !unknown(&resolved) {
            return Ok(Expr::Column(resolved?));
        }
        // The subquery's own columns win; only an unknown name reaches an enclosing row,
        // the nearest first. Field authorization is checked by that row's scope like any
        // other reference.
        let mut next = self.outer;
        while let Some(outer) = next {
            resolved = outer.scope.resolve(name, self.tx);
            if unknown(&resolved) {
                next = outer.parent.as_deref();
                continue;
            }
            let field = resolved?;
            let index = outer
                .scope
                .fields
                .iter()
                .position(|candidate| *candidate == field)
                .ok_or_else(|| Error::Validation("unknown column".into()))?;
            outer.used.set(true);
            outer.fields.borrow_mut().insert(index);
            return Ok(Expr::Param(outer.base + index));
        }
        Err(Error::Validation("unknown column".into()))
    }

    /// A literal row count in a window frame or LAG/LEAD offset.
    fn row_count(expression: &ast::Expr) -> Result<i64> {
        if let ast::Expr::Value(value) = expression
            && let ast::Value::Number(number, _) = &value.value
            && let Ok(count) = number.parse::<i64>()
            && (0..=1_000_000).contains(&count)
        {
            return Ok(count);
        }
        Err(unsupported(
            "window row counts must be integer literals from 0 to 1000000",
        ))
    }

    /// `function(...) OVER (PARTITION BY ... ORDER BY ... [ROWS ...])`.
    fn window(&mut self, function: &ast::Function) -> Result<Expr> {
        let named = self.named;
        let lookup = |name: &ast::Ident| -> Result<&'a ast::WindowSpec> {
            let name = ident(name);
            let mut found = named
                .iter()
                .filter(|definition| ident(&definition.0) == name);
            match (found.next(), found.next()) {
                (
                    Some(ast::NamedWindowDefinition(_, ast::NamedWindowExpr::WindowSpec(spec))),
                    None,
                ) => Ok(spec),
                (Some(_), None) => Err(unsupported("a named window defined as another window")),
                (None, _) => Err(Error::Validation("unknown window name".into())),
                _ => Err(Error::Validation("duplicate window name".into())),
            }
        };
        let spec = match &function.over {
            Some(ast::WindowType::WindowSpec(spec)) => spec,
            Some(ast::WindowType::NamedWindow(name)) => lookup(name)?,
            None => return Err(Error::Corruption),
        };
        let ast::WindowSpec {
            window_name,
            partition_by,
            order_by,
            window_frame,
        } = spec;
        // `OVER (base ORDER BY ... frame)` takes the base's partitioning, and its ordering
        // when it has one; the base may not carry a frame.
        let (partition_by, order_by) = match window_name {
            None => (partition_by, order_by),
            Some(base) => {
                let base = lookup(base)?;
                if base.window_name.is_some()
                    || base.window_frame.is_some()
                    || !partition_by.is_empty()
                    || (!base.order_by.is_empty() && !order_by.is_empty())
                {
                    return Err(Error::Validation(
                        "a window extending a named one may add only an ordering the base lacks and a frame; the base may not have a frame or a base".into(),
                    ));
                }
                (
                    &base.partition_by,
                    if base.order_by.is_empty() {
                        order_by
                    } else {
                        &base.order_by
                    },
                )
            }
        };
        let units = window_frame
            .as_ref()
            .map_or(ast::WindowFrameUnits::Rows, |frame| frame.units);
        let frame = match window_frame {
            None => None,
            Some(ast::WindowFrame {
                start_bound,
                end_bound,
                ..
            }) => {
                let bound = |bound: &ast::WindowFrameBound| -> Result<Option<i64>> {
                    Ok(match bound {
                        ast::WindowFrameBound::CurrentRow => Some(0),
                        ast::WindowFrameBound::Preceding(Some(rows)) => {
                            Some(-Self::row_count(rows)?)
                        }
                        ast::WindowFrameBound::Following(Some(rows)) => {
                            Some(Self::row_count(rows)?)
                        }
                        ast::WindowFrameBound::Preceding(None)
                        | ast::WindowFrameBound::Following(None) => None,
                    })
                };
                let end_bound = end_bound
                    .as_ref()
                    .unwrap_or(&ast::WindowFrameBound::CurrentRow);
                if matches!(start_bound, ast::WindowFrameBound::Following(None))
                    || matches!(end_bound, ast::WindowFrameBound::Preceding(None))
                {
                    return Err(Error::Validation(
                        "window frame cannot start at UNBOUNDED FOLLOWING or end at UNBOUNDED PRECEDING".into(),
                    ));
                }
                let (start, end) = (bound(start_bound)?, bound(end_bound)?);
                if let (Some(start), Some(end)) = (start, end)
                    && start > end
                {
                    return Err(Error::Validation(
                        "window frame starts after it ends".into(),
                    ));
                }
                match units {
                    ast::WindowFrameUnits::Rows => {}
                    // A RANGE offset is a distance in the ordering key's own type.
                    ast::WindowFrameUnits::Range => {
                        if [start, end]
                            .iter()
                            .any(|bound| bound.is_some_and(|n| n != 0))
                            && order_by.len() != 1
                        {
                            return Err(Error::Validation(
                                "a RANGE frame with an offset requires exactly one ORDER BY key"
                                    .into(),
                            ));
                        }
                    }
                    ast::WindowFrameUnits::Groups => {
                        if order_by.is_empty() {
                            return Err(Error::Validation(
                                "a GROUPS frame requires ORDER BY".into(),
                            ));
                        }
                    }
                }
                Some((start, end))
            }
        };
        if !self.allow_windows {
            return Err(unsupported(
                "window function here; supported in the select list and ORDER BY, outside aggregates and other windows",
            ));
        }
        let kind = object_name(&function.name)?.to_uppercase();
        let FunctionArguments::List(arguments) = &function.args else {
            return Err(unsupported("function argument form"));
        };
        if !arguments.clauses.is_empty() || arguments.duplicate_treatment.is_some() {
            return Err(unsupported(
                "DISTINCT or argument clauses in a window function",
            ));
        }
        // Nothing inside a window may itself be a window. An aggregate may: the query is
        // then grouped and the window runs over its groups.
        let windows = self.allow_windows;
        self.allow_windows = false;
        let (mut offset, mut default) = (1, None);
        let navigation = matches!(kind.as_str(), "LAG" | "LEAD");
        let ignore_nulls = matches!(
            function.null_treatment,
            Some(ast::NullTreatment::IgnoreNulls)
        );
        if ignore_nulls
            && !matches!(
                kind.as_str(),
                "LAG" | "LEAD" | "FIRST_VALUE" | "LAST_VALUE" | "NTH_VALUE"
            )
        {
            return Err(unsupported(
                "IGNORE NULLS on a function other than LAG, LEAD, FIRST_VALUE, LAST_VALUE and NTH_VALUE",
            ));
        }
        if frame.is_some()
            && matches!(
                kind.as_str(),
                "ROW_NUMBER"
                    | "RANK"
                    | "DENSE_RANK"
                    | "PERCENT_RANK"
                    | "CUME_DIST"
                    | "NTILE"
                    | "LAG"
                    | "LEAD"
            )
        {
            return Err(unsupported(
                "a window frame on a ranking or navigation function, which ignores it",
            ));
        }
        let argument = match (kind.as_str(), arguments.args.as_slice()) {
            ("ROW_NUMBER" | "RANK" | "DENSE_RANK" | "PERCENT_RANK" | "CUME_DIST", []) => None,
            (_, [FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)), rest @ ..])
                if navigation && rest.len() <= 2 =>
            {
                if let Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(rows))) = rest.first() {
                    offset = Self::row_count(rows)? as usize;
                } else if !rest.is_empty() {
                    return Err(unsupported("LAG/LEAD offset"));
                }
                if let Some(argument) = rest.get(1) {
                    let FunctionArg::Unnamed(FunctionArgExpr::Expr(value)) = argument else {
                        return Err(unsupported("LAG/LEAD default"));
                    };
                    default = Some(self.bind(value)?);
                }
                Some(self.bind(expr)?)
            }
            ("NTILE", [FunctionArg::Unnamed(FunctionArgExpr::Expr(rows))]) => {
                offset = Self::row_count(rows)? as usize;
                None
            }
            (
                "NTH_VALUE",
                [
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)),
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(rows)),
                ],
            ) => {
                offset = Self::row_count(rows)? as usize;
                Some(self.bind(expr)?)
            }
            ("FIRST_VALUE" | "LAST_VALUE", [FunctionArg::Unnamed(FunctionArgExpr::Expr(expr))]) => {
                Some(self.bind(expr)?)
            }
            ("COUNT", [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)]) => None,
            (
                "COUNT" | "SUM" | "AVG" | "MIN" | "MAX",
                [FunctionArg::Unnamed(FunctionArgExpr::Expr(expr))],
            ) => Some(self.bind(expr)?),
            _ => {
                return Err(unsupported(
                    "window function; ROW_NUMBER, RANK, DENSE_RANK, PERCENT_RANK, CUME_DIST, NTILE, LAG, LEAD, FIRST_VALUE, LAST_VALUE, NTH_VALUE, COUNT, SUM, AVG, MIN and MAX are supported",
                ));
            }
        };
        if offset == 0 && matches!(kind.as_str(), "NTILE" | "NTH_VALUE") {
            return Err(Error::Validation(
                "NTILE and NTH_VALUE take a positive row count".into(),
            ));
        }
        let mut partition = Vec::with_capacity(partition_by.len());
        for expression in partition_by {
            partition.push(self.bind(expression)?);
        }
        let mut order = Vec::with_capacity(order_by.len());
        for item in order_by {
            if item.with_fill.is_some() {
                return Err(unsupported("ORDER BY WITH FILL"));
            }
            let descending = match &item.options.sort {
                None | Some(ast::OrderBySort::Asc) => false,
                Some(ast::OrderBySort::Desc) => true,
                _ => return Err(unsupported("ORDER BY USING")),
            };
            order.push((
                self.bind(&item.expr)?,
                descending,
                item.options.nulls_first.unwrap_or(descending),
            ));
        }
        self.allow_windows = windows;
        if partition.len() > 16 || order.len() > 16 || self.windows.len() >= 16 {
            return Err(Error::ResourceLimit(
                "window functions, partition or ordering keys".into(),
            ));
        }
        let column = format!("__window_{}", self.windows.len());
        self.windows.push(Window {
            column: column.clone(),
            kind,
            argument,
            offset,
            default,
            frame,
            units,
            ignore_nulls,
            partition,
            order,
        });
        Ok(Expr::Column(column))
    }

    fn function(&mut self, function: &ast::Function) -> Result<Expr> {
        if function.over.is_some()
            && !function.uses_odbc_syntax
            && function.filter.is_none()
            && function.within_group.is_empty()
            && matches!(function.parameters, FunctionArguments::None)
        {
            return self.window(function);
        }
        if function.uses_odbc_syntax
            || function.over.is_some()
            || function.filter.is_some()
            || function.null_treatment.is_some()
            || !function.within_group.is_empty()
            || !matches!(function.parameters, FunctionArguments::None)
        {
            return Err(unsupported("function modifiers/windows"));
        }
        let function_name = object_name(&function.name)?;
        let name = function_name.to_uppercase();
        // CURRENT_TIMESTAMP is written without parentheses.
        if matches!(name.as_str(), "CURRENT_TIMESTAMP" | "CURRENT_DATE")
            && matches!(function.args, FunctionArguments::None)
        {
            return Ok(Expr::Call {
                name: if name == "CURRENT_DATE" {
                    "CURRENT_DATE"
                } else {
                    "NOW"
                }
                .into(),
                args: vec![],
            });
        }
        let FunctionArguments::List(arguments) = &function.args else {
            return Err(unsupported("function argument form"));
        };
        let returning = if arguments.clauses.is_empty() {
            None
        } else if let [ast::FunctionArgumentClause::JsonReturningClause(returning)] =
            arguments.clauses.as_slice()
        {
            if name != "JSON_VALUE" {
                return Err(unsupported("RETURNING is supported only for JSON_VALUE"));
            }
            let kind = match crate::ddl::data_type(&returning.data_type)? {
                db_core::DataType::Int => "INTEGER",
                db_core::DataType::Text => "TEXT",
                db_core::DataType::Bool => "BOOLEAN",
                _ => {
                    return Err(unsupported(
                        "JSON_VALUE RETURNING currently supports INTEGER, TEXT, and BOOLEAN",
                    ));
                }
            };
            Some(kind)
        } else {
            return Err(unsupported("function argument clauses"));
        };
        let aggregate = matches!(name.as_str(), "COUNT" | "SUM" | "AVG" | "MIN" | "MAX");
        if aggregate {
            if !self.allow_aggregates || arguments.args.len() != 1 {
                return Err(unsupported("aggregate location or arity"));
            }
            // Windows run after grouping, so an aggregate cannot read one.
            let prior = (self.allow_aggregates, self.allow_windows);
            (self.allow_aggregates, self.allow_windows) = (false, false);
            let argument = match &arguments.args[0] {
                FunctionArg::Unnamed(FunctionArgExpr::Wildcard) if name == "COUNT" => None,
                FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => Some(self.bind(expr)?),
                _ => return Err(unsupported("aggregate argument")),
            };
            (self.allow_aggregates, self.allow_windows) = prior;
            let distinct = matches!(
                arguments.duplicate_treatment,
                Some(ast::DuplicateTreatment::Distinct)
            );
            if argument.is_none() && distinct {
                return Err(unsupported("COUNT(DISTINCT *)"));
            }
            let column = format!("__aggregate_{}", self.aggregates.len());
            self.aggregates.push(Aggregate {
                name: column.clone(),
                kind: name,
                argument,
                distinct,
            });
            return Ok(Expr::Column(column));
        }
        if arguments.duplicate_treatment.is_some() {
            return Err(unsupported("DISTINCT on scalar function"));
        }
        let mut args = Vec::with_capacity(arguments.args.len());
        for arg in &arguments.args {
            let FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) = arg else {
                return Err(unsupported("named/wildcard function argument"));
            };
            args.push(self.bind(expr)?);
        }
        if let Some(kind) = returning {
            if args.len() != 2 {
                return Err(Error::Validation("JSON_VALUE RETURNING arity".into()));
            }
            args.push(Expr::Literal(Value::Text(kind.into())));
        }
        Ok(Expr::Call {
            name: function_name,
            args,
        })
    }
}

fn expression_bytes(expression: &Expr) -> usize {
    64usize.saturating_add(match expression {
        Expr::Literal(value) => crate::execute::value_bytes(value),
        Expr::Column(name) => name.len(),
        Expr::Param(_) => 0,
        Expr::Binary { left, right, .. } => {
            expression_bytes(left).saturating_add(expression_bytes(right))
        }
        Expr::Not(expression) | Expr::IsNull(expression) => expression_bytes(expression),
        Expr::Call { name, args } => args.iter().fold(name.len(), |size, expression| {
            size.saturating_add(expression_bytes(expression))
        }),
    })
}

pub(crate) fn ident(id: &Ident) -> String {
    if id.quote_style.is_some() {
        id.value.clone()
    } else {
        id.value.to_lowercase()
    }
}

pub(crate) fn object_name(name: &ObjectName) -> Result<String> {
    match name.0.as_slice() {
        [ObjectNamePart::Identifier(id)] => Ok(ident(id)),
        _ => Err(unsupported("qualified names outside table references")),
    }
}

fn qualified_identifiers(name: &ObjectName, maximum: usize) -> Result<Vec<String>> {
    if name.0.is_empty() || name.0.len() > maximum {
        return Err(unsupported(
            "table names support namespace.table; database qualification is unavailable",
        ));
    }
    name.0
        .iter()
        .map(|part| match part {
            ObjectNamePart::Identifier(id) if !id.value.contains('.') => Ok(ident(id)),
            _ => Err(unsupported(
                "qualified identifiers require separate identifier parts",
            )),
        })
        .collect()
}

pub(crate) fn table_name(tx: &Transaction, name: &ObjectName) -> Result<String> {
    tx.resolve_sql_name(&qualified_identifiers(name, 2)?.join("."))
}

pub(crate) fn qualifier_name(name: &ObjectName) -> Result<String> {
    Ok(qualified_identifiers(name, 2)?.join("."))
}

pub(crate) fn assignment_name(name: &ObjectName) -> Result<String> {
    Ok(qualified_identifiers(name, 3)?.join("."))
}

fn binary(operator: &BinaryOperator) -> Result<BinaryOp> {
    Ok(match operator {
        BinaryOperator::Eq => BinaryOp::Eq,
        BinaryOperator::NotEq => BinaryOp::Ne,
        BinaryOperator::Lt => BinaryOp::Lt,
        BinaryOperator::LtEq => BinaryOp::Le,
        BinaryOperator::Gt => BinaryOp::Gt,
        BinaryOperator::GtEq => BinaryOp::Ge,
        BinaryOperator::And => BinaryOp::And,
        BinaryOperator::Or => BinaryOp::Or,
        BinaryOperator::Plus => BinaryOp::Add,
        BinaryOperator::Minus => BinaryOp::Sub,
        BinaryOperator::Multiply => BinaryOp::Mul,
        BinaryOperator::Divide => BinaryOp::Div,
        _ => return Err(unsupported("binary operator")),
    })
}

fn literal(value: &ast::Value) -> Result<Value> {
    match value {
        ast::Value::Null => Ok(Value::Null),
        ast::Value::Boolean(value) => Ok(Value::Bool(*value)),
        ast::Value::SingleQuotedString(value) => Ok(Value::Text(value.clone())),
        ast::Value::Number(number, _) => number_literal(number),
        _ => Err(unsupported("literal form")),
    }
}

fn number_literal(number: &str) -> Result<Value> {
    if let Ok(value) = number.parse::<i64>() {
        return Ok(Value::Int(value));
    }
    if let Some((whole, fraction)) = number.split_once('.') {
        if fraction.is_empty()
            || !fraction.bytes().all(|c| c.is_ascii_digit())
            || fraction.len() > 38
        {
            return Err(Error::Validation("invalid exact numeric literal".into()));
        }
        let coefficient = format!("{whole}{fraction}")
            .parse::<i128>()
            .map_err(|_| Error::Validation("numeric overflow".into()))?;
        return Ok(Value::Decimal {
            coefficient,
            scale: fraction.len() as u32,
        });
    }
    Err(Error::Validation(
        "integer overflow or unsupported exponent literal".into(),
    ))
}

pub(crate) fn columns(expression: &Expr, out: &mut BTreeSet<String>) {
    match expression {
        Expr::Column(name) => {
            out.insert(name.clone());
        }
        Expr::Binary { left, right, .. } => {
            columns(left, out);
            columns(right, out);
        }
        Expr::Not(expr) | Expr::IsNull(expr) => columns(expr, out),
        Expr::Call { args, .. } => {
            for arg in args {
                columns(arg, out);
            }
        }
        Expr::Literal(_) | Expr::Param(_) => {}
    }
}

/// Compile a scalar expression for trusted catalog/routine construction. The returned
/// expression still executes through the core's labeled evaluator.
pub fn compile_expression(sql: &str, columns: &[String], parameter_count: usize) -> Result<Expr> {
    let expression = parse_scalar(sql)?;
    let scope = Scope::raw(columns.iter().cloned());
    let params = vec![Datum::input(Value::Null); parameter_count];
    let mut binder = Binder::new(&scope, None, &params);
    binder.raw_columns = true;
    binder.bind(&expression)
}

pub(crate) fn parse_scalar(sql: &str) -> Result<ast::Expr> {
    let statement = crate::parse(&format!("SELECT {sql}"))?;
    let ast::Statement::Query(query) = statement else {
        return Err(unsupported("scalar expression"));
    };
    let ast::SetExpr::Select(select) = query.body.as_ref() else {
        return Err(unsupported("scalar expression"));
    };
    let [ast::SelectItem::UnnamedExpr(expr)] = select.projection.as_slice() else {
        return Err(unsupported("scalar expression"));
    };
    crate::execute::validate_query(&query, select)?;
    if query.with.is_some()
        || !select.from.is_empty()
        || select.selection.is_some()
        || query.order_by.is_some()
        || query.limit_clause.is_some()
        || select.distinct.is_some()
        || select.having.is_some()
        || !matches!(&select.group_by, ast::GroupByExpr::Expressions(expressions, modifiers) if expressions.is_empty() && modifiers.is_empty())
    {
        return Err(unsupported("scalar expression clauses"));
    }
    Ok(expr.clone())
}
