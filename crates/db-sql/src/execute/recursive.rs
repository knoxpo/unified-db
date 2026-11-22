//! Common table expressions: column lists and `WITH RECURSIVE`.
use super::*;

/// Renames a CTE's columns by position when it declares a column list.
fn rename(mut result: LabeledResult, names: &[String]) -> Result<LabeledResult> {
    if names.is_empty() {
        return Ok(result);
    }
    let distinct: BTreeSet<&String> = names.iter().collect();
    if names.len() != result.columns.len() || distinct.len() != names.len() {
        return Err(Error::Validation(
            "CTE column list must name each column once".into(),
        ));
    }
    for row in &mut result.relation.rows {
        row.fields = positional(row, &result.columns, names)?;
    }
    result.columns = names.to_vec();
    Ok(result)
}

fn positional(row: &LabeledRow, from: &[String], to: &[String]) -> Result<BTreeMap<String, Datum>> {
    from.iter()
        .zip(to)
        .map(|(source, target)| {
            let value = row
                .fields
                .get(source)
                .cloned()
                .ok_or_else(|| Error::Validation("missing projected field".into()))?;
            Ok((target.clone(), value))
        })
        .collect()
}

fn contains(
    tx: &mut Transaction,
    rows: &[LabeledRow],
    row: &LabeledRow,
    columns: &[String],
) -> Result<bool> {
    for candidate in rows {
        tx.charge(1)?;
        if row_equal(candidate, row, columns)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Evaluates one CTE of a WITH clause.
///
/// Under `WITH RECURSIVE`, a CTE written as `anchor UNION [ALL] step` whose step reads the
/// CTE itself is iterated: the step runs against the rows the previous round added, until a
/// round adds none. `UNION` keeps a row once; `UNION ALL` keeps every row, so a cycle in
/// the data ends only at the row limit, as an error. The anchor never sees the CTE.
// ponytail: UNION compares each new row with every kept row (charged, quadratic). Hash on
// encoded keys if deep or wide recursions matter.
pub(super) fn cte(
    tx: &mut Transaction,
    cte: &ast::Cte,
    name: &str,
    params: &[Datum],
    ctes: &Ctes,
    recursive: bool,
) -> Result<LabeledResult> {
    let mut names = Vec::with_capacity(cte.alias.columns.len());
    for column in &cte.alias.columns {
        if column.data_type.is_some() {
            return Err(unsupported("types in a CTE column list"));
        }
        names.push(ident(&column.name));
    }
    let query = cte.query.as_ref();
    let (left, all, right) = match query.body.as_ref() {
        SetExpr::SetOperation {
            op: ast::SetOperator::Union,
            set_quantifier,
            left,
            right,
        } if recursive
            && query.with.is_none()
            && query.order_by.is_none()
            && query.limit_clause.is_none()
            && matches!(
                set_quantifier,
                ast::SetQuantifier::All | ast::SetQuantifier::None | ast::SetQuantifier::Distinct
            ) =>
        {
            (
                left,
                matches!(set_quantifier, ast::SetQuantifier::All),
                right,
            )
        }
        // Not of the recursive shape: an ordinary CTE, which cannot read itself.
        _ => return rename(select_with(tx, query, params, false, ctes)?, &names),
    };
    validate_modifiers(query)?;
    let anchor = rename(set_body(tx, left, params, ctes)?, &names)?;
    let columns = anchor.columns;
    let mut provenance = anchor.relation.provenance;
    // Every kept row counts against the statement's materialization budget as it is
    // kept, on top of what enclosing scopes already hold; a recursion fails when it would
    // exceed the budget, not after it has.
    let mut held = ctes.held;
    let mut keep = |tx: &Transaction, row: &LabeledRow| -> Result<()> {
        held = held.saturating_add(row_bytes(row));
        if held > tx.limits().transaction_bytes {
            return Err(Error::ResourceLimit("SQL materialized relations".into()));
        }
        Ok(())
    };
    let mut rows: Vec<LabeledRow> = Vec::new();
    for row in anchor.relation.rows {
        provenance = provenance.union(row.provenance());
        if all || !contains(tx, &rows, &row, &columns)? {
            keep(tx, &row)?;
            rows.push(row);
        }
    }
    let mut working = rows.clone();
    let mut first = true;
    loop {
        tx.charge(1)?;
        let table = Rc::new(LabeledResult {
            columns: columns.clone(),
            relation: Relation {
                rows: working,
                provenance,
            },
            affected: 0,
        });
        let used = Rc::new(Cell::new(false));
        // The step runs with the kept rows and this round's working copy both held.
        let mut scope = ctes.clone();
        scope.held = rows
            .iter()
            .fold(ctes.held, |bytes, row| bytes.saturating_add(row_bytes(row)));
        scope.hold(tx, &table)?;
        scope.results.insert(name.to_owned(), table.clone());
        scope.watch = Some((table, used.clone()));
        let step = set_body(tx, right, params, &scope)?;
        if step.columns.len() != columns.len() {
            return Err(Error::Validation("set operation arity".into()));
        }
        provenance = provenance.union(step.relation.provenance);
        let mut fresh: Vec<LabeledRow> = Vec::new();
        for row in step.relation.rows {
            provenance = provenance.union(row.provenance());
            let row = LabeledRow {
                fields: positional(&row, &step.columns, &columns)?,
                provenance: row.provenance,
            };
            if all
                || (!contains(tx, &rows, &row, &columns)? && !contains(tx, &fresh, &row, &columns)?)
            {
                keep(tx, &row)?;
                fresh.push(row);
            }
        }
        // Which rows exist depends on every row read along the way.
        tx.observe_control(provenance);
        let recursive_step = used.get();
        if first && !recursive_step {
            // The step never read the CTE: this is an ordinary UNION, evaluated once.
            rows.extend(fresh);
            break;
        }
        first = false;
        if fresh.is_empty() {
            break;
        }
        rows.extend(fresh.iter().cloned());
        if rows.len() > tx.limits().rows {
            return Err(Error::ResourceLimit("recursive CTE rows".into()));
        }
        working = fresh;
    }
    for row in &mut rows {
        row.provenance = row.provenance.union(provenance);
        for value in row.fields.values_mut() {
            *value = value.clone().with_provenance(row.provenance);
        }
    }
    Ok(LabeledResult {
        columns,
        relation: Relation { rows, provenance },
        affected: 0,
    })
}
