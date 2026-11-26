use std::collections::{HashMap, HashSet};

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
}

pub(super) struct Join<'a> {
    pub kind: JoinKind,
    pub condition: Option<&'a Expr>,
    pub left_fields: &'a [String],
    pub right_fields: &'a [String],
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum EqualityKey {
    Number(i128, u32),
    Bool(bool),
    Float(u64),
    Text(String),
    Bytes(Vec<u8>),
    Uuid([u8; 16]),
    Timestamp(i64),
}

fn family(value: &Value) -> Option<u8> {
    Some(match value {
        Value::Null => 0,
        Value::Int(_) | Value::Decimal { .. } => 1,
        Value::Bool(_) => 2,
        Value::Float(v) if v.is_finite() => 3,
        Value::Text(_) => 4,
        Value::Bytes(_) => 5,
        Value::Uuid(_) => 6,
        Value::Timestamp(_) => 7,
        _ => return None,
    })
}

pub(super) fn equality_key(value: &Value) -> Option<EqualityKey> {
    Some(match value {
        Value::Int(v) => EqualityKey::Number(i128::from(*v), 0),
        Value::Decimal { coefficient, scale } => {
            let (mut coefficient, mut scale) = (*coefficient, *scale);
            if coefficient == 0 {
                scale = 0;
            } else {
                while scale > 0 && coefficient % 10 == 0 {
                    coefficient /= 10;
                    scale -= 1;
                }
            }
            EqualityKey::Number(coefficient, scale)
        }
        Value::Bool(v) => EqualityKey::Bool(*v),
        Value::Float(v) if v.is_finite() => {
            EqualityKey::Float(if *v == 0.0 { 0 } else { v.to_bits() })
        }
        Value::Text(v) => EqualityKey::Text(v.clone()),
        Value::Bytes(v) => EqualityKey::Bytes(v.clone()),
        Value::Uuid(v) => EqualityKey::Uuid(*v),
        Value::Timestamp(v) => EqualityKey::Timestamp(*v),
        _ => return None,
    })
}

struct HashLookup<'a> {
    left_column: &'a str,
    right_rows: HashMap<EqualityKey, Vec<usize>>,
    bytes: usize,
}

/// Distinct outer keys always answered by index lookups. Beyond it, lookups are used while
/// they number at most a quarter of the inner table's rows; otherwise the table is scanned.
// ponytail: one fixed lookup-to-scan cost ratio; measure per-type costs if plans go wrong.
pub(super) const INDEX_JOIN_KEYS: usize = 256;

/// For `outer.column = inner.column` on an INNER or LEFT join of a table: the outer field
/// and the inner column.
pub(super) fn equality_path<'a>(
    source: &'a Source,
    left_fields: &[String],
) -> Option<(&'a str, &'a str)> {
    let SourceKind::Table(table) = &source.kind else {
        return None;
    };
    // A RIGHT join returns unmatched inner rows, so it needs all of them. Only a pure
    // equality can skip nonmatching pairs without suppressing errors.
    let (
        JoinKind::Inner | JoinKind::Left,
        Some(Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        }),
    ) = source.join.as_ref()?
    else {
        return None;
    };
    let (Expr::Column(a), Expr::Column(b)) = (left.as_ref(), right.as_ref()) else {
        return None;
    };
    let (outer, inner) = if left_fields.contains(a) {
        (a, b)
    } else if left_fields.contains(b) {
        (b, a)
    } else {
        return None;
    };
    let column = inner.strip_prefix(&source.alias)?.strip_prefix('.')?;
    let column = &table.columns.iter().find(|c| c.name == column)?.name;
    Some((outer, column))
}

/// An `equality_path` whose inner column is the whole primary key or a ready single-column
/// ordered index: the outer field, the inner column, and the index name (`None` = primary
/// key).
pub(super) fn probe_path<'a>(
    source: &'a Source,
    left_fields: &[String],
) -> Option<(&'a str, &'a str, Option<&'a str>)> {
    let (outer, column) = equality_path(source, left_fields)?;
    let table = source.table().ok()?;
    if table.primary_key.len() == 1 && table.primary_key[0] == column {
        return Some((outer, column, None));
    }
    table
        .indexes
        .iter()
        .filter(|index| index.state == IndexState::Ready && index.columns.len() == 1)
        .filter(|index| index.columns[0] == column)
        .max_by_key(|index| index.unique)
        .map(|index| (outer, column, Some(index.name.as_str())))
}

/// Inner-side rows of an equality join fetched by one index lookup per distinct outer key
/// instead of a scan. The ordinary join then runs on them and rechecks the condition.
///
/// `None` means the scan is required: every non-NULL outer key must have exactly the inner
/// column's type, otherwise the scan could report a comparison error the lookups would hide.
/// Rows with a NULL inner column have no index entry and never satisfy an equality.
pub(super) fn index_probe(
    tx: &mut Transaction,
    source: &Source,
    left: &Relation,
    left_fields: &[String],
) -> Result<Option<Relation>> {
    let Some((outer, column, index)) = probe_path(source, left_fields) else {
        return Ok(None);
    };
    let table = source.table()?;
    let Some(data_type) = table.columns.iter().find(|c| c.name == column) else {
        return Ok(None);
    };
    // Float keys stay on the scan: 0.0 and -0.0 are equal but need not share an index key.
    if data_type.data_type == DataType::Float {
        return Ok(None);
    }
    let inner_rows = tx.estimated_rows(&table.name);
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    for row in &left.rows {
        tx.charge(1)?;
        let Some(value) = row.fields.get(outer).map(Datum::value) else {
            return Ok(None);
        };
        if *value == Value::Null {
            continue;
        }
        let Some(key) = equality_key(value) else {
            return Ok(None);
        };
        if !exact_value(&data_type.data_type, value, false) {
            return Ok(None);
        }
        if seen.insert(key) {
            if keys.len() >= INDEX_JOIN_KEYS && (keys.len() as u64).saturating_mul(4) >= inner_rows
            {
                return Ok(None);
            }
            keys.push(value.clone());
        }
    }
    // With no key there is no lookup to take the table's labels from; the scan supplies them.
    let Some((first, rest)) = keys.split_first() else {
        return Ok(None);
    };
    if index.is_none() {
        let keys: Vec<Key> = keys.into_iter().map(|key| vec![key]).collect();
        return tx.lookup_primary_any(&table.name, &keys, None).map(Some);
    }
    let lookup = |tx: &mut Transaction, key: &Value| match index {
        Some(index) => tx.lookup_index(&table.name, index, &vec![key.clone()]),
        None => tx.lookup_primary(&table.name, &vec![key.clone()]),
    };
    let mut result = lookup(tx, first)?;
    for key in rest {
        let found = lookup(tx, key)?;
        result.provenance = result.provenance.union(found.provenance);
        result.rows.extend(found.rows);
        if result.rows.len() > tx.limits().rows {
            return Err(Error::ResourceLimit("scan rows".into()));
        }
    }
    Ok(Some(result))
}

impl<'a> Join<'a> {
    fn hash_lookup(
        &self,
        tx: &mut Transaction,
        left: &Relation,
        right: &Relation,
    ) -> Result<Option<HashLookup<'a>>> {
        // Only a pure equality can skip nonmatching pairs without suppressing errors/calls.
        let Some(Expr::Binary {
            left: a,
            op: BinaryOp::Eq,
            right: b,
        }) = self.condition
        else {
            return Ok(None);
        };
        let (Expr::Column(a), Expr::Column(b)) = (a.as_ref(), b.as_ref()) else {
            return Ok(None);
        };
        let (a, b) = if self.left_fields.contains(a) && self.right_fields.contains(b) {
            (a, b)
        } else if self.left_fields.contains(b) && self.right_fields.contains(a) {
            (b, a)
        } else {
            return Ok(None);
        };
        let mut common = 0;
        let mut bytes = 0usize;
        for (relation, column) in [(left, a), (right, b)] {
            for row in &relation.rows {
                tx.charge(1)?;
                let Some(value) = row.fields.get(column) else {
                    return Ok(None);
                };
                let Some(kind) = family(value.value()) else {
                    return Ok(None);
                };
                if kind != 0 {
                    if common != 0 && common != kind {
                        return Ok(None);
                    }
                    common = kind;
                }
                bytes = bytes.max(value_bytes(value.value()).saturating_add(192));
            }
        }
        // Account for keys, buckets, row references and the largest probe key before allocation.
        for row in &right.rows {
            tx.charge(1)?;
            bytes = bytes
                .saturating_add(value_bytes(row.fields[b].value()))
                .saturating_add(192);
            if bytes > tx.limits().transaction_bytes / 2 {
                return Ok(None);
            }
        }
        let mut right_rows = HashMap::<_, Vec<_>>::new();
        for (index, row) in right.rows.iter().enumerate() {
            tx.charge(1)?;
            if let Some(key) = equality_key(row.fields[b].value()) {
                right_rows.entry(key).or_default().push(index);
            }
        }
        Ok(Some(HashLookup {
            left_column: a,
            right_rows,
            bytes,
        }))
    }

    pub fn execute(
        &self,
        tx: &mut Transaction,
        left: Relation,
        right: Relation,
        params: &[Datum],
    ) -> Result<Relation> {
        let mut provenance = left.provenance.union(right.provenance);
        if self.condition.is_some() {
            tx.observe_control(provenance);
        }
        let lookup = self.hash_lookup(tx, &left, &right)?;
        let mut rows = Vec::new();
        let mut bytes = lookup.as_ref().map_or(0, |lookup| lookup.bytes);
        let (keep_left, keep_right) = (
            matches!(self.kind, JoinKind::Left | JoinKind::Full),
            matches!(self.kind, JoinKind::Right | JoinKind::Full),
        );
        let mut right_matched = if keep_right {
            bytes = bytes.saturating_add(right.rows.len());
            if bytes > tx.limits().transaction_bytes {
                return Err(Error::ResourceLimit("SQL join memory".into()));
            }
            vec![false; right.rows.len()]
        } else {
            Vec::new()
        };
        for left in &left.rows {
            tx.charge(1)?;
            let candidates = lookup.as_ref().map(|lookup| {
                equality_key(left.fields[lookup.left_column].value())
                    .and_then(|key| lookup.right_rows.get(&key))
                    .map_or(&[][..], Vec::as_slice)
            });
            let mut matched = false;
            let mut membership = provenance;
            for position in 0..candidates.map_or(right.rows.len(), <[usize]>::len) {
                tx.charge(1)?;
                let index = candidates.map_or(position, |indices| indices[position]);
                let right = &right.rows[index];
                let mut row = left.clone();
                row.fields.extend(right.fields.clone());
                row.provenance = left.provenance.union(right.provenance).union(provenance);
                if let Some(condition) = self.condition {
                    let value = tx.evaluate(condition, &row, params)?;
                    membership = membership.union(value.provenance());
                    provenance = provenance.union(value.provenance());
                    tx.observe_control(value.provenance());
                    if !value.value().as_bool()? {
                        continue;
                    }
                    row.provenance = row.provenance.union(value.provenance());
                }
                matched = true;
                if keep_right {
                    right_matched[index] = true;
                }
                push_row(tx, &mut rows, row, &mut bytes)?;
            }
            if keep_left && !matched {
                let mut row = left.clone();
                pad_nulls(&mut row, self.right_fields, membership);
                push_row(tx, &mut rows, row, &mut bytes)?;
            }
        }
        if keep_right {
            for (row, matched) in right.rows.into_iter().zip(right_matched) {
                tx.charge(1)?;
                if !matched {
                    let mut row = row;
                    pad_nulls(&mut row, self.left_fields, provenance);
                    push_row(tx, &mut rows, row, &mut bytes)?;
                }
            }
        }
        Ok(Relation { rows, provenance })
    }
}

fn pad_nulls(row: &mut LabeledRow, fields: &[String], provenance: Provenance) {
    row.provenance = row.provenance.union(provenance);
    for field in fields {
        row.fields
            .insert(field.clone(), Datum::derived(Value::Null, [provenance]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use db_core::{Database, Limits, binary};

    fn relation(alias: &str, values: Vec<Value>, provenance: Provenance) -> Relation {
        Relation {
            rows: values
                .into_iter()
                .enumerate()
                .map(|(id, value)| LabeledRow {
                    fields: BTreeMap::from([
                        (format!("{alias}.id"), Datum::input(Value::Int(id as i64))),
                        (format!("{alias}.key"), Datum::derived(value, [provenance])),
                    ]),
                    provenance,
                })
                .collect(),
            provenance,
        }
    }

    #[test]
    fn scalar_keys_agree_with_core_equality_including_numeric_extremes() {
        let values = [
            Value::Null,
            Value::Int(0),
            Value::Int(10),
            Value::Int(-10),
            Value::Decimal {
                coefficient: 100,
                scale: 1,
            },
            Value::Decimal {
                coefficient: -100,
                scale: 1,
            },
            Value::Decimal {
                coefficient: 0,
                scale: 38,
            },
            Value::Decimal {
                coefficient: i128::MIN,
                scale: 38,
            },
            Value::Decimal {
                coefficient: i128::MAX,
                scale: 38,
            },
            Value::Float(0.0),
            Value::Float(-0.0),
            Value::Float(1.5),
            Value::Text("a\0".into()),
            Value::Text("a".into()),
            Value::Bool(true),
            Value::Bytes(vec![0, 1]),
            Value::Uuid([1; 16]),
            Value::Timestamp(10),
        ];
        for a in &values {
            for b in &values {
                if family(a) != family(b) && family(a) != Some(0) && family(b) != Some(0) {
                    continue;
                }
                let keyed_equal = equality_key(a)
                    .zip(equality_key(b))
                    .is_some_and(|(a, b)| a == b);
                assert_eq!(
                    keyed_equal,
                    binary(BinaryOp::Eq, a, b).unwrap() == Value::Bool(true),
                    "{a:?} vs {b:?}"
                );
            }
        }
    }

    #[test]
    fn hash_and_nested_joins_agree_for_nulls_duplicates_outer_rows_and_labels() {
        let database = Database::memory().unwrap();
        let session = database.admin_session("join");
        let equality = Expr::eq(Expr::column("b.key"), Expr::column("a.key"));
        let reference = Expr::Binary {
            left: Box::new(equality.clone()),
            op: BinaryOp::And,
            right: Box::new(Expr::Literal(Value::Bool(true))),
        };
        let left_fields = ["a.id".into(), "a.key".into()];
        let right_fields = ["b.id".into(), "b.key".into()];
        for seed in 0i64..40 {
            let values = |offset: i64| {
                (0..seed % 13)
                    .map(|index| {
                        let n = (index * 7 + seed + offset) % 5;
                        if n == 0 {
                            Value::Null
                        } else if index % 2 == 0 {
                            Value::Int(n)
                        } else {
                            Value::Decimal {
                                coefficient: i128::from(n) * 10,
                                scale: 1,
                            }
                        }
                    })
                    .collect()
            };
            let left = relation("a", values(0), Provenance::Durable);
            let right = relation("b", values(2), Provenance::Volatile);
            for kind in [
                JoinKind::Inner,
                JoinKind::Left,
                JoinKind::Right,
                JoinKind::Full,
            ] {
                let join = Join {
                    kind,
                    condition: Some(&equality),
                    left_fields: &left_fields,
                    right_fields: &right_fields,
                };
                let mut tx = database.begin(&session).unwrap();
                assert!(join.hash_lookup(&mut tx, &left, &right).unwrap().is_some());
                let actual = join
                    .execute(&mut tx, left.clone(), right.clone(), &[])
                    .unwrap();
                let mut tx = database.begin(&session).unwrap();
                let expected = Join {
                    condition: Some(&reference),
                    ..join
                }
                .execute(&mut tx, left.clone(), right.clone(), &[])
                .unwrap();
                assert_eq!(actual.rows, expected.rows, "seed {seed}");
                assert_eq!(actual.provenance, expected.provenance, "seed {seed}");
            }
        }
    }

    #[test]
    fn incompatible_values_preserve_errors_and_small_budgets_use_fallback() {
        let equality = Expr::eq(Expr::column("a.key"), Expr::column("b.key"));
        let left_fields = ["a.key".into()];
        let right_fields = ["b.key".into()];
        let join = Join {
            kind: JoinKind::Inner,
            condition: Some(&equality),
            left_fields: &left_fields,
            right_fields: &right_fields,
        };
        let database = Database::memory().unwrap();
        let mut tx = database.begin(&database.admin_session("join")).unwrap();
        let left = relation("a", vec![Value::Int(1)], Provenance::Durable);
        let right = relation("b", vec![Value::Text("1".into())], Provenance::Durable);
        assert!(join.hash_lookup(&mut tx, &left, &right).unwrap().is_none());
        assert!(matches!(
            join.execute(&mut tx, left.clone(), right, &[]),
            Err(Error::Validation(_))
        ));
        let database = database.with_limits(Limits {
            transaction_bytes: 512,
            ..Limits::default()
        });
        let mut tx = database.begin(&database.admin_session("join")).unwrap();
        let right = relation("b", vec![Value::Int(1)], Provenance::Durable);
        assert!(join.hash_lookup(&mut tx, &left, &right).unwrap().is_none());
        assert_eq!(
            join.execute(&mut tx, left.clone(), right.clone(), &[])
                .unwrap()
                .rows
                .len(),
            1
        );
        tx.cancel();
        assert_eq!(
            join.execute(&mut tx, left, right, &[]).unwrap_err(),
            Error::Cancelled
        );
    }

    #[test]
    fn sparse_join_builds_linear_candidates_instead_of_cartesian_pairs() {
        let database = Database::memory().unwrap();
        let mut tx = database.begin(&database.admin_session("join")).unwrap();
        let values = || (0..2000).map(Value::Int).collect();
        let left = relation("a", values(), Provenance::Durable);
        let right = relation("b", values(), Provenance::Durable);
        let equality = Expr::eq(Expr::column("a.key"), Expr::column("b.key"));
        let left_fields = ["a.key".into()];
        let right_fields = ["b.key".into()];
        let join = Join {
            kind: JoinKind::Inner,
            condition: Some(&equality),
            left_fields: &left_fields,
            right_fields: &right_fields,
        };
        let lookup = join.hash_lookup(&mut tx, &left, &right).unwrap().unwrap();
        assert_eq!(lookup.right_rows.len(), 2000);
        assert!(lookup.right_rows.values().all(|rows| rows.len() == 1));
        assert_eq!(
            join.execute(&mut tx, left, right, &[]).unwrap().rows.len(),
            2000
        );
    }
}
