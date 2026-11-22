//! Window functions: a value per row computed over the row's partition.
use super::*;
use crate::bind::Window;

fn same(a: &[Datum], b: &[Datum]) -> Result<bool> {
    for (a, b) in a.iter().zip(b) {
        if a.value().compare(b.value())? != Ordering::Equal {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Adds each window's value to every row under the window's hidden column. Rows keep their
/// order; nothing is filtered.
///
/// With ORDER BY the frame of a row is its partition from the first row through the row's
/// last peer (the SQL default, `RANGE UNBOUNDED PRECEDING`); without it, the whole
/// partition. Rows that tie on every ordering key are peers and receive the same value,
/// except from ROW_NUMBER, which numbers them in input order.
// ponytail: partitions are found by pairwise comparison and a running aggregate is
// recomputed for every peer group, so a large partition costs quadratic charged work.
// Hash partitions and keep accumulators if window queries over large inputs matter.
pub(super) fn compute(
    tx: &mut Transaction,
    relation: &mut Relation,
    windows: &[Window],
    params: &[Datum],
) -> Result<()> {
    for window in windows {
        let specs: Vec<OrderingSpec> = window
            .order
            .iter()
            .map(|(expression, descending, nulls_first)| OrderingSpec {
                expression: expression.clone(),
                descending: *descending,
                nulls_first: *nulls_first,
            })
            .collect();
        // A partition: its key, and each row with its ordering keys and original position.
        type Members = Vec<(LabeledRow, Vec<Datum>)>;
        let mut partitions: Vec<(Vec<Datum>, Members)> = Vec::new();
        let count = relation.rows.len();
        for (position, row) in std::mem::take(&mut relation.rows).into_iter().enumerate() {
            tx.charge(1)?;
            let mut key = Vec::with_capacity(window.partition.len());
            for expression in &window.partition {
                key.push(tx.evaluate(expression, &row, params)?);
            }
            let mut keys = Vec::with_capacity(specs.len() + 1);
            for spec in &specs {
                let value = tx.evaluate(&spec.expression, &row, params)?;
                if matches!(value.value(), Value::File(_)) {
                    return Err(unsupported("ordering object-storage files"));
                }
                keys.push(value);
            }
            // Beyond the ordering specs, so never compared: where the row goes back.
            keys.push(Datum::input(Value::Int(position as i64)));
            let mut found = None;
            for (index, (existing, _)) in partitions.iter().enumerate() {
                tx.charge(1)?;
                if same(existing, &key)? {
                    found = Some(index);
                    break;
                }
            }
            match found {
                Some(index) => partitions[index].1.push((row, keys)),
                None => partitions.push((key, vec![(row, keys)])),
            }
        }
        let mut placed: Vec<Option<LabeledRow>> = (0..count).map(|_| None).collect();
        for (key, mut members) in partitions {
            sort_results(tx, &mut members, &specs)?;
            // Every value depends on which rows share the partition and how they order.
            let mut provenance = relation.provenance;
            for datum in key.iter().chain(members.iter().flat_map(|(_, keys)| keys)) {
                provenance = provenance.union(datum.provenance());
            }
            for (row, _) in &members {
                provenance = provenance.union(row.provenance);
            }
            let frame: Vec<LabeledRow> = match window.kind.as_str() {
                "ROW_NUMBER" | "RANK" | "DENSE_RANK" => Vec::new(),
                _ => members.iter().map(|(row, _)| row.clone()).collect(),
            };
            let aggregate = Aggregate {
                name: window.column.clone(),
                kind: window.kind.clone(),
                argument: window.argument.clone(),
                distinct: false,
            };
            // Peers tie on every ordering key, under the same NULL placement as the sort.
            let peers = |a: &[Datum], b: &[Datum]| -> Result<bool> {
                for ((a, b), spec) in a.iter().zip(b).zip(&specs) {
                    if compare_order(a.value(), b.value(), spec)? != Ordering::Equal {
                        return Ok(false);
                    }
                }
                Ok(true)
            };
            let ordered = specs.len();
            let (mut start, mut groups) = (0, 0i64);
            while start < members.len() {
                let mut end = start + 1;
                while ordered > 0
                    && end < members.len()
                    && peers(&members[start].1, &members[end].1)?
                {
                    tx.charge(1)?;
                    end += 1;
                }
                // Without ORDER BY every row of the partition is a peer of every other.
                if ordered == 0 {
                    end = members.len();
                }
                groups += 1;
                let shared = match window.kind.as_str() {
                    "ROW_NUMBER" => None,
                    "RANK" => Some(Datum::derived(Value::Int(start as i64 + 1), [provenance])),
                    "DENSE_RANK" => Some(Datum::derived(Value::Int(groups), [provenance])),
                    _ => Some(aggregate_value(
                        tx,
                        &frame[..end],
                        &aggregate,
                        params,
                        provenance,
                    )?),
                };
                for (offset, (row, _)) in members[start..end].iter_mut().enumerate() {
                    let value = shared.clone().unwrap_or_else(|| {
                        Datum::derived(Value::Int((start + offset) as i64 + 1), [provenance])
                    });
                    row.fields.insert(window.column.clone(), value);
                }
                start = end;
            }
            for (row, mut keys) in members {
                let Some(Value::Int(position)) = keys.pop().map(|datum| datum.value().clone())
                else {
                    return Err(Error::Corruption);
                };
                placed[position as usize] = Some(row);
            }
        }
        relation.rows = placed
            .into_iter()
            .collect::<Option<_>>()
            .ok_or(Error::Corruption)?;
    }
    Ok(())
}
