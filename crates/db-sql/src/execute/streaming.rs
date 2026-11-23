use std::collections::HashMap;

use super::*;

#[derive(Default)]
struct Accumulator {
    count: i64,
    total: Option<Datum>,
}

struct AggregateInput<'a> {
    fields: &'a [String],
    values: &'a [Datum],
    provenance: Provenance,
}
impl AggregateInput<'_> {
    fn evaluate(
        &self,
        tx: &mut db_core::ScalarWork<'_>,
        expr: &Expr,
        params: &[Datum],
    ) -> Result<Datum> {
        tx.evaluate_projected(expr, self.fields, self.values, self.provenance, params)
    }
}

impl Accumulator {
    fn add(
        &mut self,
        tx: &mut db_core::ScalarWork<'_>,
        aggregate: &Aggregate,
        row: &AggregateInput<'_>,
        params: &[Datum],
        provenance: &mut Provenance,
    ) -> Result<()> {
        tx.charge(1)?;
        let value = match &aggregate.argument {
            Some(expr) => row.evaluate(tx, expr, params)?,
            None => Datum::input(Value::Int(1)),
        };
        *provenance = provenance.union(value.provenance()).union(row.provenance);
        tx.observe_control(*provenance);
        if value.value() == &Value::Null {
            return Ok(());
        }
        self.count = self
            .count
            .checked_add(1)
            .ok_or_else(|| Error::ResourceLimit("aggregate count".into()))?;
        if aggregate.kind == "COUNT" {
            return Ok(());
        }
        if matches!(aggregate.kind.as_str(), "SUM" | "AVG")
            && !matches!(
                value.value(),
                Value::Int(_) | Value::Decimal { .. } | Value::Float(_)
            )
        {
            return Err(Error::Validation("SUM/AVG requires numeric input".into()));
        }
        self.total = Some(match self.total.take() {
            None => value,
            Some(total) => {
                tx.charge(1)?;
                match aggregate.kind.as_str() {
                    "SUM" | "AVG" => Datum::derived(
                        db_core::binary(BinaryOp::Add, total.value(), value.value())?,
                        [*provenance],
                    ),
                    "MIN" | "MAX" => {
                        let compared = value.value().compare(total.value())?;
                        if (aggregate.kind == "MIN" && compared == Ordering::Less)
                            || (aggregate.kind == "MAX" && compared == Ordering::Greater)
                        {
                            value
                        } else {
                            total
                        }
                    }
                    _ => return Err(unsupported("aggregate")),
                }
            }
        });
        Ok(())
    }
    fn finish(self, aggregate: &Aggregate, provenance: Provenance) -> Result<Datum> {
        let value = if aggregate.kind == "COUNT" {
            Value::Int(self.count)
        } else if aggregate.kind == "AVG" && self.count > 0 {
            average(
                self.total.as_ref().expect("nonempty accumulator").value(),
                self.count as usize,
            )?
        } else {
            self.total
                .map_or(Value::Null, |value| value.value().clone())
        };
        Ok(Datum::derived(value, [provenance]))
    }
    fn bytes(&self) -> usize {
        128 + self.total.as_ref().map_or(0, |v| value_bytes(v.value()))
    }
}

pub(super) fn average(total: &Value, count: usize) -> Result<Value> {
    let divisor = count as i128;
    Ok(match total {
        Value::Int(value) => Value::Decimal {
            coefficient: i128::from(*value)
                .checked_mul(1_000_000)
                .ok_or_else(|| Error::Validation("AVG overflow".into()))?
                / divisor,
            scale: 6,
        },
        Value::Decimal { coefficient, scale } => Value::Decimal {
            coefficient: coefficient
                .checked_mul(1_000_000)
                .ok_or_else(|| Error::Validation("AVG overflow".into()))?
                / divisor,
            scale: scale
                .checked_add(6)
                .filter(|s| *s <= 38)
                .ok_or_else(|| Error::Validation("AVG scale overflow".into()))?,
        },
        Value::Float(value) => Value::Float(*value / count as f64),
        _ => return Err(Error::Validation("AVG requires numeric input".into())),
    })
}

fn rename(row: &mut LabeledRow, alias: &str) {
    row.fields = std::mem::take(&mut row.fields)
        .into_iter()
        .map(|(name, value)| (format!("{alias}.{name}"), value))
        .collect();
}

// Only fixed scalar group columns use hashing. Other expressions and DISTINCT keep
// the existing comparison-based implementation, including its bounded failure behavior.
fn scalar_expression(expr: &Expr) -> bool {
    match expr {
        Expr::Column(_) | Expr::Literal(_) | Expr::Param(_) => true,
        Expr::Binary { left, right, .. } => scalar_expression(left) && scalar_expression(right),
        Expr::Not(value) | Expr::IsNull(value) => scalar_expression(value),
        Expr::Call { .. } => false,
    }
}

fn unqualify(expression: &Expr, prefix: &str) -> Expr {
    match expression {
        Expr::Column(name) => Expr::Column(name.strip_prefix(prefix).unwrap_or(name).to_owned()),
        Expr::Binary { left, op, right } => Expr::Binary {
            left: Box::new(unqualify(left, prefix)),
            op: *op,
            right: Box::new(unqualify(right, prefix)),
        },
        Expr::Not(value) => Expr::Not(Box::new(unqualify(value, prefix))),
        Expr::IsNull(value) => Expr::IsNull(Box::new(unqualify(value, prefix))),
        _ => expression.clone(),
    }
}

pub(super) fn aggregate(
    tx: &mut Transaction,
    sources: &[Source],
    predicate: Option<&Expr>,
    group: &[Expr],
    aggregates: &[Aggregate],
    params: &[Datum],
    access: Option<&Access>,
) -> Result<Option<Relation>> {
    let [source] = sources else { return Ok(None) };
    let SourceKind::Table(table) = &source.kind else {
        return Ok(None);
    };
    let (lower, upper) = match access {
        None => (None, None),
        Some(Access::PrimaryRange { lower, upper }) => (
            lower.as_ref().map(|(k, b)| (k, *b)),
            upper.as_ref().map(|(k, b)| (k, *b)),
        ),
        _ => return Ok(None),
    };
    if predicate.is_some_and(|expr| !scalar_expression(expr))
        || aggregates.iter().any(|a| {
            a.distinct
                || a.argument
                    .as_ref()
                    .is_some_and(|expr| !scalar_expression(expr))
        })
        || group.iter().any(|expr| {
            let Expr::Column(name) = expr else {
                return true;
            };
            !table.columns.iter().any(|c| {
                name == &format!("{}.{}", source.alias, c.name)
                    && matches!(
                        c.data_type,
                        DataType::Int
                            | DataType::Text
                            | DataType::Bool
                            | DataType::Bytes
                            | DataType::Uuid
                            | DataType::Timestamp
                            | DataType::Decimal { .. }
                    )
            })
        })
    {
        return Ok(None);
    }
    if group.is_empty()
        && predicate.is_none()
        && aggregates
            .iter()
            .all(|aggregate| aggregate.kind == "COUNT" && aggregate.argument.is_none())
    {
        if 1024usize.saturating_add(aggregates.len().saturating_mul(256))
            > tx.limits().transaction_bytes
        {
            return Err(Error::ResourceLimit("SQL aggregate memory".into()));
        }
        let mut count = 0i64;
        let provenance = tx.visit_values(&table.name, &[], lower, upper, |tx, _, _| {
            tx.charge(aggregates.len() as u64)?;
            count = count
                .checked_add(1)
                .ok_or_else(|| Error::ResourceLimit("aggregate count".into()))?;
            Ok(true)
        })?;
        return Ok(Some(Relation {
            rows: vec![LabeledRow {
                fields: aggregates
                    .iter()
                    .map(|aggregate| {
                        (
                            aggregate.name.clone(),
                            Datum::derived(Value::Int(count), [provenance]),
                        )
                    })
                    .collect(),
                provenance,
            }],
            provenance,
        }));
    }
    let mut referenced = BTreeSet::new();
    for expression in group
        .iter()
        .chain(predicate)
        .chain(aggregates.iter().filter_map(|a| a.argument.as_ref()))
    {
        columns(expression, &mut referenced);
    }
    let fields: Vec<String> = referenced
        .into_iter()
        .map(|name| {
            name.strip_prefix(&format!("{}.", source.alias))
                .unwrap_or(&name)
                .to_owned()
        })
        .collect();
    let prefix = format!("{}.", source.alias);
    let prepared_group = group
        .iter()
        .map(|expr| unqualify(expr, &prefix))
        .collect::<Vec<_>>();
    let prepared_predicate = predicate.map(|expr| unqualify(expr, &prefix));
    let prepared_aggregates = aggregates
        .iter()
        .cloned()
        .map(|mut aggregate| {
            aggregate.argument = aggregate
                .argument
                .as_ref()
                .map(|expr| unqualify(expr, &prefix));
            aggregate
        })
        .collect::<Vec<_>>();
    let group_slots = prepared_group
        .iter()
        .map(|expr| {
            let Expr::Column(name) = expr else {
                unreachable!("scalar group columns checked")
            };
            fields
                .iter()
                .position(|field| field == name)
                .expect("referenced group field")
        })
        .collect::<Vec<_>>();
    let input_plan_bytes = fields.iter().fold(0usize, |bytes, field| {
        bytes
            .saturating_add(256 + std::mem::size_of::<Datum>())
            .saturating_add(field.len().saturating_mul(2))
    });
    let single_integer_group = group_slots.len() == 1
        && table.columns.iter().any(|column| {
            column.name == fields[group_slots[0]] && matches!(column.data_type, DataType::Int)
        });
    let mut positions = HashMap::new();
    let mut groups: Vec<(Vec<Datum>, Vec<Accumulator>)> = Vec::new();
    let mut keys = Vec::with_capacity(group.len());
    let mut hashed = Vec::with_capacity(group.len());
    let mut bytes = 0usize;
    let mut provenance = table.storage.provenance();
    let scanned = tx.visit_values(
        &table.name,
        &fields,
        lower,
        upper,
        |tx, values, row_provenance| {
            tx.scalar_work(|tx| {
                let mut row = AggregateInput {
                    fields: &fields,
                    values,
                    provenance: row_provenance,
                };
                let input_bytes = values.iter().fold(input_plan_bytes, |bytes, value| {
                    bytes.saturating_add(value_bytes(value.value()))
                });
                provenance = provenance.union(row.provenance);
                if let Some(predicate) = &prepared_predicate {
                    let value = row.evaluate(tx, predicate, params)?;
                    provenance = provenance.union(value.provenance());
                    tx.observe_control(provenance);
                    if !value.value().as_bool()? {
                        return Ok(true);
                    }
                    row.provenance = row.provenance.union(value.provenance());
                }
                let scratch_bytes = group_slots.iter().fold(0usize, |bytes, slot| {
                    bytes.saturating_add(2usize.saturating_mul(
                        128usize.saturating_add(value_bytes(values[*slot].value())),
                    ))
                });
                if bytes
                    .saturating_add(input_bytes)
                    .saturating_add(scratch_bytes)
                    > tx.limits().transaction_bytes
                {
                    return Err(Error::ResourceLimit("SQL aggregate memory".into()));
                }
                keys.clear();
                hashed.clear();
                for expr in &prepared_group {
                    keys.push(row.evaluate(tx, expr, params)?);
                }
                for key in &keys {
                    provenance = provenance.union(key.provenance());
                }
                tx.observe_control(provenance);
                let mut position = if group.is_empty() && !groups.is_empty() {
                    Some(0)
                } else if single_integer_group && groups.len() <= 8 {
                    groups
                        .iter()
                        .position(|(stored, _)| stored[0].value() == keys[0].value())
                } else {
                    None
                };
                if position.is_none() {
                    for value in &keys {
                        hashed.push(if value.value() == &Value::Null {
                            None
                        } else {
                            Some(
                                join::equality_key(value.value())
                                    .ok_or_else(|| unsupported("group key"))?,
                            )
                        });
                    }
                    position = positions.get(&hashed).copied();
                }
                let index = match position {
                    Some(index) => index,
                    None => {
                        let added = 1024usize
                            .saturating_add(
                                keys.iter()
                                    .map(|key| 2 * (128 + value_bytes(key.value())))
                                    .sum::<usize>(),
                            )
                            .saturating_add(aggregates.len().saturating_mul(256));
                        bytes = bytes.saturating_add(added);
                        if bytes
                            .saturating_add(input_bytes)
                            .saturating_add(scratch_bytes)
                            > tx.limits().transaction_bytes
                            || groups.len() >= tx.limits().rows
                        {
                            return Err(Error::ResourceLimit("SQL aggregate memory/rows".into()));
                        }
                        let index = groups.len();
                        positions.insert(hashed.clone(), index);
                        groups.push((
                            keys.clone(),
                            aggregates.iter().map(|_| Accumulator::default()).collect(),
                        ));
                        index
                    }
                };
                let states = &mut groups[index].1;
                let before = states.iter().map(Accumulator::bytes).sum::<usize>();
                for (state, aggregate) in states.iter_mut().zip(&prepared_aggregates) {
                    state.add(tx, aggregate, &row, params, &mut provenance)?;
                }
                bytes = bytes
                    .saturating_sub(before)
                    .saturating_add(states.iter().map(Accumulator::bytes).sum::<usize>());
                if bytes
                    .saturating_add(input_bytes)
                    .saturating_add(scratch_bytes)
                    > tx.limits().transaction_bytes
                {
                    return Err(Error::ResourceLimit("SQL aggregate memory".into()));
                }
                Ok(true)
            })
        },
    )?;
    provenance = provenance.union(scanned);
    if groups.is_empty() && group.is_empty() {
        groups.push((
            vec![],
            aggregates.iter().map(|_| Accumulator::default()).collect(),
        ));
    }
    let rows = groups
        .into_iter()
        .map(|(keys, states)| {
            let mut row = LabeledRow {
                fields: BTreeMap::new(),
                provenance,
            };
            for (i, key) in keys.into_iter().enumerate() {
                row.fields
                    .insert(format!("__group_{i}"), key.with_provenance(provenance));
            }
            for (state, aggregate) in states.into_iter().zip(aggregates) {
                row.fields
                    .insert(aggregate.name.clone(), state.finish(aggregate, provenance)?);
            }
            Ok(row)
        })
        .collect::<Result<_>>()?;
    Ok(Some(Relation { rows, provenance }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn ordered_join(
    tx: &mut Transaction,
    sources: &[Source],
    projections: &[Projection],
    order: &[OrderingSpec],
    limit: Option<&Expr>,
    offset: Option<&Expr>,
    params: &[Datum],
) -> Result<Option<Relation>> {
    let Some(first) = sources.first() else {
        return Ok(None);
    };
    let SourceKind::Table(table) = &first.kind else {
        return Ok(None);
    };
    // One table with no ORDER BY reads in primary-key order as well: the scan's own order.
    if (order.len() != table.primary_key.len() && !(order.is_empty() && sources.len() == 1))
        || limit.is_none()
        || limit
            .into_iter()
            .chain(offset)
            .any(|expr| !matches!(expr, Expr::Literal(_) | Expr::Param(_)))
        || projections
            .iter()
            .any(|p| !matches!(p.expression, Expr::Column(_) | Expr::Literal(_)))
    {
        return Ok(None);
    }
    if !order.iter().zip(&table.primary_key).all(|(order, key)| !order.descending && matches!(&order.expression, Expr::Column(name) if name == &format!("{}.{}", first.alias, key)) && table.columns.iter().any(|c| &c.name == key && matches!(c.data_type, DataType::Int | DataType::Text | DataType::Timestamp))) { return Ok(None) }
    let mut left_fields = first.scope.fields.clone();
    let mut paths = Vec::new();
    for source in &sources[1..] {
        let Some((outer, inner, None)) = join::probe_path(source, &left_fields) else {
            return Ok(None);
        };
        let inner_type = &source
            .table()?
            .columns
            .iter()
            .find(|c| c.name == inner)
            .expect("bound field")
            .data_type;
        let outer_type = sources.iter().find_map(|s| {
            s.table()
                .ok()?
                .columns
                .iter()
                .find(|c| outer == format!("{}.{}", s.alias, c.name))
                .map(|c| &c.data_type)
        });
        if outer_type != Some(inner_type) || matches!(inner_type, DataType::Float) {
            return Ok(None);
        }
        paths.push(outer.to_owned());
        left_fields.extend(source.scope.fields.iter().cloned());
    }
    let empty = LabeledRow::default();
    let limit = bound_count(tx, limit, &empty, params, usize::MAX)?;
    let offset = bound_count(tx, offset, &empty, params, 0)?;
    let Some(target) = limit.0.checked_add(offset.0) else {
        return Ok(None);
    };
    if limit.0 == 0 || target > tx.limits().rows {
        return Ok(None);
    }
    let mut rows = Vec::new();
    let mut bytes = 0;
    let mut provenance = limit.1.union(offset.1);
    let mut referenced = BTreeSet::new();
    for expression in projections
        .iter()
        .map(|p| &p.expression)
        .chain(order.iter().map(|o| &o.expression))
        .chain(sources.iter().filter_map(|s| s.join.as_ref()?.1.as_ref()))
    {
        columns(expression, &mut referenced);
    }
    let prefix = format!("{}.", first.alias);
    let fields = referenced
        .into_iter()
        .filter_map(|name| name.strip_prefix(&prefix).map(str::to_owned))
        .collect();
    let scanned = tx.visit_rows(&table.name, Some(&fields), None, None, |tx, mut row| {
        rename(&mut row, &first.alias);
        let mut relation = Relation {
            provenance: row.provenance,
            rows: vec![row],
        };
        let mut fields = first.scope.fields.clone();
        for (source, outer) in sources[1..].iter().zip(&paths) {
            let key = relation
                .rows
                .first()
                .and_then(|row| row.fields.get(outer))
                .filter(|value| value.value() != &Value::Null)
                .map(|v| vec![v.value().clone()]);
            let mut right = match key {
                Some(key) => tx.lookup_primary(&source.table()?.name, &key)?,
                None => Relation {
                    rows: vec![],
                    provenance: source.table()?.storage.provenance(),
                },
            };
            for row in &mut right.rows {
                rename(row, &source.alias);
            }
            let (kind, condition) = source.join.as_ref().expect("probe join");
            relation = Join {
                kind: *kind,
                condition: condition.as_ref(),
                left_fields: &fields,
                right_fields: &source.scope.fields,
            }
            .execute(tx, relation, right, params)?;
            fields.extend(source.scope.fields.iter().cloned());
        }
        provenance = provenance.union(relation.provenance);
        for row in relation.rows {
            push_row(tx, &mut rows, row, &mut bytes)?;
        }
        Ok(rows.len() < target)
    })?;
    Ok(Some(Relation {
        rows,
        provenance: provenance.union(scanned),
    }))
}

/// `ORDER BY` plain scalar columns with a `LIMIT` over one whole table: reads only the named
/// columns and keeps just the rows that can still be among the first `limit + offset`,
/// instead of building and sorting every row. The caller orders and cuts the survivors.
///
/// Key columns are declared Int, Text or Bool, so no comparison between two rows can fail
/// and skipping a row hides no error. Ties keep scan order, as the stable sort does.
pub(super) fn top_rows(
    tx: &mut Transaction,
    sources: &[Source],
    projections: &[Projection],
    order: &[OrderingSpec],
    limit: Option<&Expr>,
    offset: Option<&Expr>,
    params: &[Datum],
) -> Result<Option<Relation>> {
    let [source] = sources else {
        return Ok(None);
    };
    let SourceKind::Table(table) = &source.kind else {
        return Ok(None);
    };
    if order.is_empty()
        || limit.is_none()
        || limit
            .into_iter()
            .chain(offset)
            .any(|expr| !matches!(expr, Expr::Literal(_) | Expr::Param(_)))
    {
        return Ok(None);
    }
    let prefix = format!("{}.", source.alias);
    let column = |expr: &Expr| {
        let Expr::Column(name) = expr else {
            return None;
        };
        let name = name.strip_prefix(&prefix)?;
        table.columns.iter().find(|column| column.name == name)
    };
    // Key columns first, then the other projected columns, each once.
    let mut fields: Vec<String> = Vec::new();
    for spec in order {
        let Some(key) = column(&spec.expression) else {
            return Ok(None);
        };
        if !matches!(
            key.data_type,
            DataType::Int | DataType::Text | DataType::Bool
        ) || fields.contains(&key.name)
        {
            return Ok(None);
        }
        fields.push(key.name.clone());
    }
    for projection in projections {
        let Some(projected) = column(&projection.expression) else {
            return Ok(None);
        };
        if !fields.contains(&projected.name) {
            fields.push(projected.name.clone());
        }
    }
    let empty = LabeledRow::default();
    let limit = bound_count(tx, limit, &empty, params, usize::MAX)?;
    let offset = bound_count(tx, offset, &empty, params, 0)?;
    let Some(wanted) = limit.0.checked_add(offset.0) else {
        return Ok(None);
    };
    if wanted == 0 || wanted > tx.limits().rows / 2 {
        return Ok(None);
    }
    struct Kept {
        position: usize,
        values: Vec<Datum>,
        provenance: Provenance,
        bytes: usize,
    }
    let before = |a: (&[Datum], usize), b: (&[Datum], usize)| {
        for ((x, y), spec) in a.0.iter().zip(b.0).zip(order) {
            match compare_order(x.value(), y.value(), spec) {
                Ok(Ordering::Equal) | Err(_) => {}
                Ok(decided) => return decided,
            }
        }
        a.1.cmp(&b.1)
    };
    let mut kept: Vec<Kept> = Vec::new();
    // Bytes of every row in `kept`, charged against the same budget the general path uses.
    let mut held = 0usize;
    // Once `wanted` rows are held, the last of them in order: later rows must beat it.
    let mut bar: Option<(Vec<Datum>, usize)> = None;
    let mut position = 0usize;
    let prune = |kept: &mut Vec<Kept>, bar: &mut Option<(Vec<Datum>, usize)>| {
        if kept.len() > wanted {
            kept.select_nth_unstable_by(wanted - 1, |a, b| {
                before((&a.values, a.position), (&b.values, b.position))
            });
            kept.truncate(wanted);
        }
        if kept.len() == wanted {
            let last = &kept[wanted - 1];
            *bar = Some((last.values.clone(), last.position));
        }
        kept.iter()
            .fold(0usize, |sum, row| sum.saturating_add(row.bytes))
    };
    let budget = tx.limits().transaction_bytes;
    let scanned = tx.visit_values(&table.name, &fields, None, None, |_, values, provenance| {
        position += 1;
        if let Some((bar, bar_position)) = &bar
            && before((values, position), (bar, *bar_position)) != Ordering::Less
        {
            return Ok(true);
        }
        let bytes = values.iter().fold(128usize, |sum, value| {
            sum.saturating_add(value_bytes(value.value()))
        });
        held = held.saturating_add(bytes);
        kept.push(Kept {
            position,
            values: values.to_vec(),
            provenance,
            bytes,
        });
        if held > budget || kept.len() >= wanted.saturating_mul(2).max(64) {
            held = prune(&mut kept, &mut bar);
            if held > budget {
                return Err(Error::ResourceLimit("SQL ordered limit memory".into()));
            }
        }
        Ok(true)
    })?;
    prune(&mut kept, &mut bar);
    // Selection leaves the survivors in no particular order. Hand them on in their final
    // order, ties by scan position, so the caller's stable sort has nothing left to decide.
    kept.sort_unstable_by(|a, b| before((&a.values, a.position), (&b.values, b.position)));
    let names: Vec<String> = fields
        .iter()
        .map(|field| format!("{prefix}{field}"))
        .collect();
    let rows = kept
        .into_iter()
        .map(|row| LabeledRow {
            fields: names.iter().cloned().zip(row.values).collect(),
            provenance: row.provenance,
        })
        .collect();
    Ok(Some(Relation {
        rows,
        provenance: scanned.union(limit.1).union(offset.1),
    }))
}
