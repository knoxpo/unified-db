use crate::*;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinaryOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Add,
    Sub,
    Mul,
    Div,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Expr {
    Literal(Value),
    Column(String),
    Param(usize),
    Binary {
        left: Box<Expr>,
        op: BinaryOp,
        right: Box<Expr>,
    },
    Not(Box<Expr>),
    IsNull(Box<Expr>),
    Call {
        name: String,
        args: Vec<Expr>,
    },
}
impl Expr {
    pub fn column(name: impl Into<String>) -> Self {
        Self::Column(name.into())
    }
    pub fn eq(left: Expr, right: Expr) -> Self {
        Self::Binary {
            left: Box::new(left),
            op: BinaryOp::Eq,
            right: Box::new(right),
        }
    }
}

#[derive(Clone, Copy)]
enum EvaluationRow<'a> {
    Labeled(&'a LabeledRow),
    Projected {
        fields: &'a [String],
        values: &'a [Datum],
        provenance: Provenance,
        check_clocks: bool,
    },
}
impl<'a> EvaluationRow<'a> {
    fn provenance(self) -> Provenance {
        match self {
            Self::Labeled(row) => row.provenance,
            Self::Projected { provenance, .. } => provenance,
        }
    }
    fn get(self, name: &str) -> Option<&'a Datum> {
        match self {
            Self::Labeled(row) => row.fields.get(name),
            Self::Projected { fields, values, .. } => fields
                .iter()
                .position(|field| field == name)
                .and_then(|index| values.get(index)),
        }
    }
}

/// CPU-only scalar work over already authorized values. It cannot read or write storage.
/// Cancellation and the exact work limit are checked for every operation; deadlines
/// bracket the scope. Discard partial local results if the scope returns an error.
pub struct ScalarWork<'a> {
    transaction: &'a mut Transaction,
}
impl ScalarWork<'_> {
    pub fn charge(&mut self, work: u64) -> Result<()> {
        self.transaction.charge_work(work, false)
    }
    pub fn observe_control(&mut self, provenance: Provenance) {
        self.transaction.observe_control(provenance);
    }
    pub fn limits(&self) -> &Limits {
        self.transaction.limits()
    }
    pub fn evaluate_projected(
        &mut self,
        expr: &Expr,
        fields: &[String],
        values: &[Datum],
        provenance: Provenance,
        params: &[Datum],
    ) -> Result<Datum> {
        self.transaction
            .evaluate_projection(expr, (fields, values), provenance, params, false)
    }
}

impl Transaction {
    /// Runs one bounded row's CPU-only scalar work. Failure, cancellation and both deadlines
    /// are checked before its result is returned, so a late result is never accepted. On
    /// entry the deadlines are rechecked only if 1,024 units of work have passed since the
    /// clocks were last read, which the previous row's return did. The facade exposes no database effects.
    pub fn scalar_work<T>(
        &mut self,
        evaluate: impl FnOnce(&mut ScalarWork<'_>) -> Result<T>,
    ) -> Result<T> {
        self.deadline_checkpoint()?;
        let result = evaluate(&mut ScalarWork { transaction: self });
        self.charge(0)?;
        result
    }
    pub fn evaluate(&mut self, expr: &Expr, row: &LabeledRow, params: &[Datum]) -> Result<Datum> {
        self.evaluate_row(expr, EvaluationRow::Labeled(row), params)
    }
    /// Evaluates scalar expressions over authorized projected values without a row map.
    /// Uses the same operators, labels, recursion guard and work/deadline checks as `evaluate`.
    /// Context-dependent calls require the ordinary labeled-row evaluator.
    pub fn evaluate_projected(
        &mut self,
        expr: &Expr,
        fields: &[String],
        values: &[Datum],
        provenance: Provenance,
        params: &[Datum],
    ) -> Result<Datum> {
        self.evaluate_projection(expr, (fields, values), provenance, params, true)
    }
    fn evaluate_projection(
        &mut self,
        expr: &Expr,
        projection: (&[String], &[Datum]),
        provenance: Provenance,
        params: &[Datum],
        check_clocks: bool,
    ) -> Result<Datum> {
        let (fields, values) = projection;
        if fields.len() != values.len() {
            self.observe_control(
                values
                    .iter()
                    .fold(provenance, |p, v| p.union(v.provenance())),
            );
            return Err(Error::Validation("projection arity".into()));
        }
        self.evaluate_row(
            expr,
            EvaluationRow::Projected {
                fields,
                values,
                provenance,
                check_clocks,
            },
            params,
        )
    }
    fn evaluate_row(
        &mut self,
        expr: &Expr,
        row: EvaluationRow<'_>,
        params: &[Datum],
    ) -> Result<Datum> {
        if self.evaluation_depth >= 64 {
            return Err(Error::ResourceLimit("expression/policy recursion".into()));
        }
        self.evaluation_depth += 1;
        let result = self.evaluate_inner(expr, row, params);
        self.evaluation_depth -= 1;
        result
    }
    fn evaluate_inner(
        &mut self,
        expr: &Expr,
        row: EvaluationRow<'_>,
        params: &[Datum],
    ) -> Result<Datum> {
        match row {
            EvaluationRow::Projected { check_clocks, .. } => self.charge_work(1, check_clocks)?,
            EvaluationRow::Labeled(_) => self.charge(1)?,
        }
        match expr {
            Expr::Literal(v) => Ok(Datum::input(v.clone())),
            Expr::Column(n) => {
                if let Some(v) = row.get(n) {
                    Ok(v.clone().with_provenance(row.provenance()))
                } else {
                    self.observe_control(row.provenance());
                    Err(Error::Validation("unknown or denied field".into()))
                }
            }
            Expr::Param(i) => params
                .get(*i)
                .cloned()
                .ok_or_else(|| Error::Validation("missing parameter".into())),
            Expr::Binary { left, op, right } => {
                // An operand that is a column, parameter or literal is read in place rather
                // than copied. Each is still charged as the general path charges it.
                fn leaf<'a>(
                    expr: &'a Expr,
                    row: EvaluationRow<'a>,
                    params: &'a [Datum],
                ) -> Option<(&'a Value, Provenance)> {
                    match expr {
                        Expr::Literal(value) => Some((value, Provenance::Durable)),
                        Expr::Column(name) => row
                            .get(name)
                            .map(|v| (v.value(), v.provenance().union(row.provenance()))),
                        Expr::Param(index) => {
                            params.get(*index).map(|v| (v.value(), v.provenance()))
                        }
                        _ => None,
                    }
                }
                if let (Some((a, a_label)), Some((b, b_label))) =
                    (leaf(left, row, params), leaf(right, row, params))
                {
                    match row {
                        EvaluationRow::Projected { check_clocks, .. } => {
                            self.charge_work(2, check_clocks)?
                        }
                        EvaluationRow::Labeled(_) => self.charge(2)?,
                    }
                    let result = binary(*op, a, b);
                    if result.is_err() {
                        self.observe_control(a_label.union(b_label));
                    }
                    return Ok(Datum::derived(result?, [a_label, b_label]));
                }
                let a = self.evaluate_row(left, row, params)?;
                let b = self.evaluate_row(right, row, params)?;
                let result = binary(*op, a.value(), b.value());
                if result.is_err() {
                    self.observe_control(a.provenance().union(b.provenance()));
                }
                Ok(Datum::derived(result?, [a.provenance(), b.provenance()]))
            }
            Expr::Not(e) => {
                let a = self.evaluate_row(e, row, params)?;
                let value = if a.value() == &Value::Null {
                    Value::Null
                } else {
                    match a.value().as_bool() {
                        Ok(v) => Value::Bool(!v),
                        Err(e) => {
                            self.observe_control(a.provenance());
                            return Err(e);
                        }
                    }
                };
                Ok(Datum::derived(value, [a.provenance()]))
            }
            Expr::IsNull(e) => {
                let a = self.evaluate_row(e, row, params)?;
                Ok(Datum::derived(
                    Value::Bool(a.value() == &Value::Null),
                    [a.provenance()],
                ))
            }
            // CASE evaluates conditions in order and only the result it chooses, so a branch
            // that would fail is harmless unless taken. Arguments are condition and result
            // pairs followed by the ELSE result.
            Expr::Call { name, args } if name == "CASE" => {
                let mut control = row.provenance();
                for branch in args.chunks(2) {
                    let chosen = match branch {
                        [condition, result] => {
                            // Whether this condition runs, and so whether it can fail,
                            // depends on the conditions before it.
                            let test = self.evaluate_row(condition, row, params);
                            if test.is_err() {
                                self.observe_control(control);
                            }
                            let test = test?;
                            control = control.union(test.provenance());
                            let holds = match test.value() {
                                Value::Null => Ok(false),
                                value => value.as_bool(),
                            };
                            if holds.is_err() {
                                self.observe_control(control);
                            }
                            holds?.then_some(result)
                        }
                        [otherwise] => Some(otherwise),
                        _ => None,
                    };
                    if let Some(result) = chosen {
                        // Which result runs, and so whether it fails, depends on every
                        // condition evaluated so far.
                        let value = self.evaluate_row(result, row, params);
                        if value.is_err() {
                            self.observe_control(control);
                        }
                        let value = value?;
                        return Ok(Datum::derived(
                            value.value().clone(),
                            [control, value.provenance()],
                        ));
                    }
                }
                Err(Error::Validation("CASE without an ELSE result".into()))
            }
            // COALESCE stops at its first argument that is not NULL; later ones never run.
            Expr::Call { name, args } if name.eq_ignore_ascii_case("COALESCE") => {
                let mut control = row.provenance();
                for argument in args {
                    let value = self.evaluate_row(argument, row, params);
                    if value.is_err() {
                        self.observe_control(control);
                    }
                    let value = value?;
                    control = control.union(value.provenance());
                    if value.value() != &Value::Null {
                        return Ok(Datum::derived(value.value().clone(), [control]));
                    }
                }
                Ok(Datum::derived(Value::Null, [control]))
            }
            Expr::Call { name, args } => {
                let values = args
                    .iter()
                    .map(|a| self.evaluate_row(a, row, params))
                    .collect::<Result<Vec<_>>>()?;
                let p = values
                    .iter()
                    .fold(row.provenance(), |p, v| p.union(v.provenance()));
                let result = match row {
                    EvaluationRow::Labeled(row) => self.call_scalar(name, &values, row),
                    EvaluationRow::Projected { .. } => {
                        Err(Error::Unsupported("calls require a labeled row".into()))
                    }
                };
                if result.is_err() {
                    self.observe_control(p);
                }
                result
            }
        }
    }
    fn call_scalar(&mut self, name: &str, args: &[Datum], row: &LabeledRow) -> Result<Datum> {
        let n = name.to_ascii_uppercase();
        let p = args
            .iter()
            .fold(row.provenance, |p, a| p.union(a.provenance()));
        if (n.starts_with("JSON_") || matches!(n.as_str(), "LOWER" | "UPPER" | "LENGTH"))
            && args.first().is_some_and(|v| v.value() == &Value::Null)
        {
            return Ok(Datum::derived(Value::Null, [p]));
        }
        // The wall clock in microseconds since 1970, read once per transaction.
        if matches!(n.as_str(), "NOW" | "CURRENT_TIMESTAMP") && args.is_empty() {
            let micros = *self.clock.get_or_insert_with(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .and_then(|elapsed| i64::try_from(elapsed.as_micros()).ok())
                    .unwrap_or(0)
            });
            return Ok(Datum::derived(Value::Timestamp(micros), [p]));
        }
        // The UTC day of that same instant.
        if n == "CURRENT_DATE" && args.is_empty() {
            let now = self.call_scalar("NOW", &[], row)?;
            let Value::Timestamp(micros) = now.value() else {
                return Err(Error::Corruption);
            };
            let days = i32::try_from(micros.div_euclid(86_400_000_000))
                .map_err(|_| Error::Validation("cast result out of range".into()))?;
            return Ok(Datum::derived(Value::Date(days), [p]));
        }
        let plain: Vec<&Value> = args.iter().map(Datum::value).collect();
        // Text functions do work in proportion to their input, and LIKE in proportion to
        // text times pattern; charge it before doing it.
        let sizes: Vec<u64> = plain
            .iter()
            .map(|value| match value {
                Value::Text(text) => text.len() as u64,
                Value::Bytes(bytes) => bytes.len() as u64,
                _ => 0,
            })
            .collect();
        let work = match (n.as_str(), sizes.as_slice()) {
            ("LIKE" | "ILIKE" | "REGEXP_LIKE" | "SIMILAR", [text, pattern, ..]) => {
                text.saturating_mul(pattern + 1)
            }
            // These build a result larger than their input: every match becomes the
            // replacement, and padding fills to the requested width.
            ("LIKE_ANY", [text, _, _, _, patterns @ ..]) => text.saturating_mul(
                patterns
                    .iter()
                    .fold(patterns.len() as u64, |sum, size| sum.saturating_add(*size)),
            ),
            ("REPLACE", [text, _, to]) => text.saturating_mul(to + 1),
            ("REGEXP_REPLACE", [text, pattern, to, ..]) => {
                text.saturating_mul(pattern.saturating_add(*to) + 1)
            }
            ("LPAD" | "RPAD", [text, ..]) => text.saturating_add(match plain.get(1) {
                Some(Value::Int(width)) => u64::try_from(*width).unwrap_or(0).saturating_mul(4),
                _ => 0,
            }),
            _ => sizes.iter().sum(),
        };
        self.charge(work / 64)?;
        // Compiling a pattern costs up to its bounded program size whatever the text, so
        // it is charged at that bound, once per distinct pattern of the transaction.
        if let Some(source) = crate::scalar::regex_source(&n, &plain) {
            const COMPILE_WORK: u64 = (1 << 20) / 64;
            const CACHED: usize = 16;
            let key = source?;
            if !self.regexes.contains_key(&key) {
                self.charge(COMPILE_WORK)?;
                let compiled = crate::scalar::regex(&key.0, key.1)?;
                if self.regexes.len() >= CACHED {
                    self.regexes.clear();
                }
                self.regexes.insert(key.clone(), compiled);
            }
            if n == "REGEXP_REPLACE" {
                let global = match plain.get(3) {
                    Some(flags) => flags.text()?.contains('g'),
                    None => false,
                };
                let replaced = crate::scalar::regex_replace(
                    &self.regexes[&key],
                    plain[0].text()?,
                    plain[2].text()?,
                    global,
                )?;
                return Ok(Datum::derived(replaced, [p]));
            }
            let matched = self.regexes[&key].is_match(plain[0].text()?);
            return Ok(Datum::derived(Value::Bool(matched), [p]));
        }
        if let Some(result) = crate::scalar::call(&n, &plain) {
            return Ok(Datum::derived(result?, [p]));
        }
        let value = match (n.as_str(), args) {
            ("CURRENT_TENANT_ID", []) => Value::Text(self.tenant().to_owned()),
            ("LOWER", [s]) => Value::Text(s.value().text()?.to_lowercase()),
            ("UPPER", [s]) => Value::Text(s.value().text()?.to_uppercase()),
            ("LENGTH", [s]) => Value::Int(
                i64::try_from(s.value().text()?.chars().count())
                    .map_err(|_| Error::ResourceLimit("text length".into()))?,
            ),
            ("COALESCE", _) => args
                .iter()
                .find(|a| a.value() != &Value::Null)
                .map_or(Value::Null, |a| a.value().clone()),
            ("JSON_PARSE", [v]) => Value::Json(crate::parse_json(v.value().text()?)?),
            ("MOD", [a, b]) => modulo(a.value(), b.value())?,
            // The target is the serialized data type the SQL adapter bound, or NUMERIC for
            // a decimal of whatever scale the value has.
            ("CAST" | "TRY_CAST", [v, target]) => {
                let converted = match target.value().text()? {
                    "NUMERIC" => crate::cast::numeric(v.value()),
                    target => crate::cast::cast(
                        v.value(),
                        &serde_json::from_str(target)
                            .map_err(|_| Error::Validation("cast target".into()))?,
                    ),
                };
                match converted {
                    // A value that does not convert; an unsupported target still fails.
                    Err(Error::Validation(_)) if n == "TRY_CAST" => Value::Null,
                    converted => converted?,
                }
            }
            ("JSON_EXISTS", [v, path]) => Value::Bool(
                crate::json_path(json_value(v.value())?, path.value().text()?)?.is_some(),
            ),
            ("JSON_VALUE", [v, path]) | ("JSON_VALUE", [v, path, _]) => {
                let value = crate::json_path(json_value(v.value())?, path.value().text()?)?;
                let result = value.map_or(Ok(Value::Null), json_scalar)?;
                if let Some(t) = args.get(2)
                    && result != Value::Null
                {
                    match t.value().text()?.to_ascii_uppercase().as_str() {
                        "INTEGER" | "INT" | "BIGINT" if matches!(result, Value::Int(_)) => {}
                        "TEXT" | "VARCHAR" if matches!(result, Value::Text(_)) => {}
                        "BOOLEAN" | "BOOL" if matches!(result, Value::Bool(_)) => {}
                        _ => return Err(Error::Validation("typed JSON extraction".into())),
                    }
                }
                result
            }
            ("JSON_CONTAINS", [v, c]) => Value::Bool(crate::json_contains(
                json_value(v.value())?,
                json_value(c.value())?,
            )),
            ("JSON_MEMBER", [v, c]) => {
                let candidate = json_value(c.value())?;
                let array = json_value(v.value())?
                    .as_array()
                    .ok_or_else(|| Error::Validation("JSON array required".into()))?;
                Value::Bool(array.iter().any(|x| crate::json::json_equal(x, candidate)))
            }
            ("JSON_EXPAND", [v, path]) => {
                let value = crate::json_path(json_value(v.value())?, path.value().text()?)?;
                match value {
                    None | Some(serde_json::Value::Null) => Value::Array(vec![]),
                    Some(v) => Value::Array(
                        v.as_array()
                            .ok_or_else(|| Error::Validation("JSON array required".into()))?
                            .iter()
                            .cloned()
                            .map(Value::Json)
                            .collect(),
                    ),
                }
            }
            ("JSON_EXPAND", [v]) => Value::Array(
                json_value(v.value())?
                    .as_array()
                    .ok_or_else(|| Error::Validation("JSON array required".into()))?
                    .iter()
                    .cloned()
                    .map(Value::Json)
                    .collect(),
            ),
            ("SEARCH_MATCH", [table, index, key, q]) | ("SEARCH_SCORE", [table, index, key, q]) => {
                let key = match key.value() {
                    Value::Array(k) => k.clone(),
                    v => vec![v.clone()],
                };
                let (score, searched) = self.search_score(
                    table.value().text()?,
                    index.value().text()?,
                    q.value().text()?,
                    &key,
                )?;
                let v = if n == "SEARCH_MATCH" {
                    Value::Bool(score.is_some())
                } else {
                    score.map_or(Value::Null, Value::Float)
                };
                return Ok(Datum::derived(v, [p, searched]));
            }
            ("GRAPH_EXISTS", [edge, from, to, hops]) => {
                let from = match from.value() {
                    Value::Array(k) => k.clone(),
                    v => vec![v.clone()],
                };
                let to = match to.value() {
                    Value::Array(k) => k.clone(),
                    v => vec![v.clone()],
                };
                let hops = if let Value::Int(n) = hops.value() {
                    usize::try_from(*n).map_err(|_| Error::Validation("hop count".into()))?
                } else {
                    return Err(Error::Validation("hop count".into()));
                };
                let r = self.traverse(edge.value().text()?, &from, hops, false)?;
                let table = self.table(edge.value().text()?)?;
                let e = table
                    .edge
                    .ok_or_else(|| Error::Validation("not an edge table".into()))?;
                let target = self.table(&e.to_table)?;
                let yes = r
                    .rows
                    .iter()
                    .any(|r| target.key(&r.values()).is_ok_and(|k| k == to));
                return Ok(Datum::derived(Value::Bool(yes), [p, r.provenance]));
            }
            _ => {
                let routine = self
                    .routine(name)
                    .or_else(|_| self.routine(&name.to_ascii_lowercase()))
                    .map_err(|_| {
                        Error::Unsupported(format!("function {n} or argument signature"))
                    })?;
                if !routine.read_only {
                    return Err(Error::Denied);
                }
                return self.call(&routine.name, args).map(|v| v.with_provenance(p));
            }
        };
        Ok(Datum::derived(value, [p]))
    }
}
fn json_value(v: &Value) -> Result<&serde_json::Value> {
    if let Value::Json(v) = v {
        Ok(v)
    } else {
        Err(Error::Validation("expected JSON".into()))
    }
}
pub(crate) fn json_scalar(v: &serde_json::Value) -> Result<Value> {
    match v {
        serde_json::Value::Null => Ok(Value::Null),
        serde_json::Value::Bool(v) => Ok(Value::Bool(*v)),
        serde_json::Value::String(v) => Ok(Value::Text(v.clone())),
        serde_json::Value::Number(n) => {
            if let Some(n) = n.as_i64() {
                Ok(Value::Int(n))
            } else {
                let number = parse_number(&n.to_string())?;
                if let Value::Decimal { coefficient, scale } = &number
                    && let Some(divisor) = 10i128.checked_pow(*scale)
                    && coefficient % divisor == 0
                    && let Ok(n) = i64::try_from(coefficient / divisor)
                {
                    return Ok(Value::Int(n));
                }
                Ok(number)
            }
        }
        _ => Err(Error::Validation("JSON scalar required".into())),
    }
}
pub fn parse_number(s: &str) -> Result<Value> {
    if !s.contains(['.', 'e', 'E']) {
        return s
            .parse::<i64>()
            .map(Value::Int)
            .map_err(|_| Error::Validation("integer overflow".into()));
    }
    let (base, exp) = s.split_once(['e', 'E']).map_or(Ok((s, 0i32)), |(s, e)| {
        e.parse::<i32>()
            .map(|e| (s, e))
            .map_err(|_| Error::Validation("numeric exponent".into()))
    })?;
    let (a, b) = base.split_once('.').unwrap_or((base, ""));
    let mut c = format!("{a}{b}")
        .parse::<i128>()
        .map_err(|_| Error::Validation("decimal overflow".into()))?;
    let scale = i32::try_from(b.len())
        .unwrap_or(i32::MAX)
        .checked_sub(exp)
        .ok_or_else(|| Error::Validation("decimal scale".into()))?;
    let scale = if scale < 0 {
        c = c
            .checked_mul(
                10i128
                    .checked_pow(scale.unsigned_abs())
                    .ok_or_else(|| Error::Validation("decimal overflow".into()))?,
            )
            .ok_or_else(|| Error::Validation("decimal overflow".into()))?;
        0
    } else {
        scale as u32
    };
    if scale > 38 {
        return Err(Error::Validation("decimal scale".into()));
    }
    Ok(Value::Decimal {
        coefficient: c,
        scale,
    })
}
pub fn binary(op: BinaryOp, a: &Value, b: &Value) -> Result<Value> {
    use BinaryOp::*;
    if matches!(op, And | Or) {
        let aa = if a == &Value::Null {
            None
        } else {
            Some(a.as_bool()?)
        };
        let bb = if b == &Value::Null {
            None
        } else {
            Some(b.as_bool()?)
        };
        return Ok(match (op, aa, bb) {
            (And, Some(false), _) | (And, _, Some(false)) => Value::Bool(false),
            (Or, Some(true), _) | (Or, _, Some(true)) => Value::Bool(true),
            (_, Some(a), Some(b)) => Value::Bool(if op == And { a && b } else { a || b }),
            _ => Value::Null,
        });
    }
    if a == &Value::Null || b == &Value::Null {
        return Ok(Value::Null);
    }
    if matches!(op, Eq | Ne)
        && let (Value::Json(a), Value::Json(b)) = (a, b)
    {
        let equal = crate::json::json_equal(a, b);
        return Ok(Value::Bool(if op == Eq { equal } else { !equal }));
    }
    // Two intervals are equal exactly when both parts are, even where they do not order.
    if matches!(op, Eq | Ne)
        && let (Value::Interval { .. }, Value::Interval { .. }) = (a, b)
    {
        return Ok(Value::Bool((a == b) == (op == Eq)));
    }
    if matches!(op, Eq | Ne | Lt | Le | Gt | Ge) {
        let c = a.compare(b)?;
        return Ok(Value::Bool(match op {
            Eq => c == Ordering::Equal,
            Ne => c != Ordering::Equal,
            Lt => c.is_lt(),
            Le => !c.is_gt(),
            Gt => c.is_gt(),
            Ge => !c.is_lt(),
            _ => unreachable!(),
        }));
    }
    let fail = || Error::Validation("numeric overflow or division by zero".into());
    if let Some(result) = temporal(op, a, b) {
        return result.ok_or_else(fail);
    }
    match (a, b) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(
            match op {
                Add => a.checked_add(*b),
                Sub => a.checked_sub(*b),
                Mul => a.checked_mul(*b),
                Div => a.checked_div(*b),
                _ => None,
            }
            .ok_or_else(fail)?,
        )),
        (Value::Float(a), Value::Float(b)) => {
            let v = match op {
                Add => a + b,
                Sub => a - b,
                Mul => a * b,
                Div if *b != 0.0 => a / b,
                _ => return Err(fail()),
            };
            if !v.is_finite() {
                return Err(fail());
            }
            Ok(Value::Float(v))
        }
        (
            Value::Decimal {
                coefficient: a,
                scale: sa,
            },
            Value::Decimal {
                coefficient: b,
                scale: sb,
            },
        ) => {
            let s = sa.max(sb);
            let aa = a
                .checked_mul(10i128.checked_pow(s - sa).ok_or_else(fail)?)
                .ok_or_else(fail)?;
            let bb = b
                .checked_mul(10i128.checked_pow(s - sb).ok_or_else(fail)?)
                .ok_or_else(fail)?;
            let (c, scale) = match op {
                Add => (aa.checked_add(bb).ok_or_else(fail)?, *s),
                Sub => (aa.checked_sub(bb).ok_or_else(fail)?, *s),
                Mul => (
                    a.checked_mul(*b).ok_or_else(fail)?,
                    sa.checked_add(*sb).filter(|s| *s <= 38).ok_or_else(fail)?,
                ),
                Div => {
                    if bb == 0 || aa.checked_rem(bb).ok_or_else(fail)? != 0 {
                        return Err(fail());
                    }
                    (aa.checked_div(bb).ok_or_else(fail)?, 0)
                }
                _ => return Err(fail()),
            };
            Ok(Value::Decimal {
                coefficient: c,
                scale,
            })
        }
        (Value::Int(a), Value::Decimal { .. }) => binary(
            op,
            &Value::Decimal {
                coefficient: i128::from(*a),
                scale: 0,
            },
            b,
        ),
        (Value::Decimal { .. }, Value::Int(b)) => binary(
            op,
            a,
            &Value::Decimal {
                coefficient: i128::from(*b),
                scale: 0,
            },
        ),
        _ => Err(Error::Validation("numeric operands required".into())),
    }
}

/// Exact remainder of truncated division: the result has the sign of the dividend, and a
/// decimal result keeps the larger scale. NULL if either operand is. DOUBLE is refused.
fn modulo(a: &Value, b: &Value) -> Result<Value> {
    let fail = || Error::Validation("numeric overflow or division by zero".into());
    let exact = |value: &Value| match value {
        Value::Int(v) => Ok((i128::from(*v), 0)),
        Value::Decimal { coefficient, scale } => Ok((*coefficient, *scale)),
        _ => Err(Error::Validation(
            "MOD requires INTEGER or DECIMAL operands".into(),
        )),
    };
    if a == &Value::Null || b == &Value::Null {
        return Ok(Value::Null);
    }
    let ((a, sa), (b, sb)) = (exact(a)?, exact(b)?);
    let scale = sa.max(sb);
    let align = |value: i128, from: u32| {
        10i128
            .checked_pow(scale - from)
            .and_then(|factor| value.checked_mul(factor))
            .ok_or_else(fail)
    };
    let (a, b) = (align(a, sa)?, align(b, sb)?);
    if b == 0 {
        return Err(fail());
    }
    // `checked_rem` reports the minimum over -1 as overflow; the remainder is zero.
    let remainder = if b == -1 { 0 } else { a % b };
    Ok(if scale == 0 {
        Value::Int(i64::try_from(remainder).map_err(|_| fail())?)
    } else {
        Value::Decimal {
            coefficient: remainder,
            scale,
        }
    })
}

/// Timestamp and interval arithmetic; `None` when the operands are not of that kind, and
/// `Some(None)` when the result does not fit.
///
/// A timestamp plus an interval moves by the months on the UTC calendar first, then by
/// the microseconds. The difference of two timestamps is an interval of microseconds
/// only. Intervals add, subtract and scale by an integer part by part.
fn temporal(op: BinaryOp, a: &Value, b: &Value) -> Option<Option<Value>> {
    use BinaryOp::{Add, Mul, Sub};
    let interval = |months: Option<i32>, micros: Option<i64>| {
        Some(Value::Interval {
            months: months?,
            micros: micros?,
        })
    };
    let midnight = |day: i32| i64::from(day).checked_mul(86_400_000_000);
    // A date stays within the years the type holds.
    let date = |day: Option<i32>| {
        day.filter(|day| (-719_162..=2_932_896).contains(day))
            .map(Value::Date)
    };
    let shift = |at: i64, months: Option<i32>, micros: Option<i64>| {
        crate::cast::add_months(at, months?)?
            .checked_add(micros?)
            .map(Value::Timestamp)
    };
    Some(match (op, a, b) {
        (Add, Value::Timestamp(at), Value::Interval { months, micros })
        | (Add, Value::Interval { months, micros }, Value::Timestamp(at)) => {
            shift(*at, Some(*months), Some(*micros))
        }
        (Sub, Value::Timestamp(at), Value::Interval { months, micros }) => {
            shift(*at, months.checked_neg(), micros.checked_neg())
        }
        (Sub, Value::Timestamp(a), Value::Timestamp(b)) => interval(Some(0), a.checked_sub(*b)),
        // A date moves by whole days, and with a time or an interval becomes a timestamp
        // starting from its midnight.
        (Add, Value::Date(day), Value::Int(days)) | (Add, Value::Int(days), Value::Date(day)) => {
            date(
                i32::try_from(*days)
                    .ok()
                    .and_then(|days| day.checked_add(days)),
            )
        }
        (Sub, Value::Date(day), Value::Int(days)) => date(
            i32::try_from(*days)
                .ok()
                .and_then(|days| day.checked_sub(days)),
        ),
        (Sub, Value::Date(a), Value::Date(b)) => Some(Value::Int(i64::from(*a) - i64::from(*b))),
        (Add, Value::Date(day), Value::Time(time)) | (Add, Value::Time(time), Value::Date(day)) => {
            midnight(*day)
                .and_then(|at| at.checked_add(*time))
                .map(Value::Timestamp)
        }
        (Add, Value::Date(day), Value::Interval { months, micros })
        | (Add, Value::Interval { months, micros }, Value::Date(day)) => {
            midnight(*day).and_then(|at| shift(at, Some(*months), Some(*micros)))
        }
        (Sub, Value::Date(day), Value::Interval { months, micros }) => {
            midnight(*day).and_then(|at| shift(at, months.checked_neg(), micros.checked_neg()))
        }
        // A time moves around the clock: the interval's whole days and months do not
        // change the time of day.
        (Add, Value::Time(time), Value::Interval { micros, .. })
        | (Add, Value::Interval { micros, .. }, Value::Time(time)) => Some(Value::Time(
            (time.rem_euclid(86_400_000_000) + micros.rem_euclid(86_400_000_000))
                .rem_euclid(86_400_000_000),
        )),
        (Sub, Value::Time(time), Value::Interval { micros, .. }) => Some(Value::Time(
            (time.rem_euclid(86_400_000_000) - micros.rem_euclid(86_400_000_000))
                .rem_euclid(86_400_000_000),
        )),
        (Sub, Value::Time(a), Value::Time(b)) => interval(Some(0), a.checked_sub(*b)),
        (
            Add,
            Value::Interval {
                months: a,
                micros: x,
            },
            Value::Interval {
                months: b,
                micros: y,
            },
        ) => interval(a.checked_add(*b), x.checked_add(*y)),
        (
            Sub,
            Value::Interval {
                months: a,
                micros: x,
            },
            Value::Interval {
                months: b,
                micros: y,
            },
        ) => interval(a.checked_sub(*b), x.checked_sub(*y)),
        (Mul, Value::Interval { months, micros }, Value::Int(n))
        | (Mul, Value::Int(n), Value::Interval { months, micros }) => interval(
            i32::try_from(*n).ok().and_then(|n| months.checked_mul(n)),
            micros.checked_mul(*n),
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod modulo_tests {
    use super::*;

    #[test]
    fn modulo_is_the_exact_remainder_of_truncated_division() {
        let int = Value::Int;
        let dec = |coefficient: i128, scale| Value::Decimal { coefficient, scale };
        // The sign follows the dividend, never the divisor.
        for (a, b, r) in [
            (7, 3, 1),
            (-7, 3, -1),
            (7, -3, 1),
            (-7, -3, -1),
            (6, 3, 0),
            (2, 5, 2),
        ] {
            assert_eq!(modulo(&int(a), &int(b)).unwrap(), int(r), "{a} % {b}");
            // a = (a / b) * b + (a % b) with truncating division.
            assert_eq!((a / b) * b + r, a);
        }
        assert_eq!(modulo(&int(i64::MIN), &int(-1)).unwrap(), int(0));
        assert_eq!(
            modulo(&int(i64::MAX), &int(i64::MIN)).unwrap(),
            int(i64::MAX)
        );
        // 7.5 % 2 = 1.5, -7.25 % 0.5 = -0.25, 7 % 2.0 = 1.0 at the larger scale.
        assert_eq!(modulo(&dec(75, 1), &int(2)).unwrap(), dec(15, 1));
        assert_eq!(modulo(&dec(-725, 2), &dec(5, 1)).unwrap(), dec(-25, 2));
        assert_eq!(modulo(&int(7), &dec(20, 1)).unwrap(), dec(10, 1));
        assert_eq!(modulo(&Value::Null, &int(0)).unwrap(), Value::Null);
        assert_eq!(modulo(&int(1), &Value::Null).unwrap(), Value::Null);
        for (a, b) in [
            (int(1), int(0)),
            (dec(10, 1), dec(0, 3)),
            (int(1), Value::Float(2.0)),
            (Value::Text("7".into()), int(2)),
            // Aligning the scales overflows.
            (dec(i128::MAX, 0), dec(1, 38)),
        ] {
            assert!(
                matches!(modulo(&a, &b), Err(Error::Validation(_))),
                "{a:?} % {b:?}"
            );
        }
    }
}
