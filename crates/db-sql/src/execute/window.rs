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

/// Every expression a window evaluates per row.
pub(super) fn expressions_mut(window: &mut Window) -> impl Iterator<Item = &mut Expr> {
    window
        .argument
        .iter_mut()
        .chain(window.default.iter_mut())
        .chain(window.partition.iter_mut())
        .chain(window.order.iter_mut().map(|(expression, ..)| expression))
}

/// Adds each window's value to every row under the window's hidden column. Rows keep their
/// order; nothing is filtered.
///
/// Without a ROWS frame, and with ORDER BY, the frame of a row is its partition from the
/// first row through the row's last peer (the SQL default, `RANGE UNBOUNDED PRECEDING`);
/// without ORDER BY, the whole partition. A ROWS frame counts rows in sorted order.
/// LAG and LEAD read the row a fixed number of positions away in the partition; FIRST_VALUE,
/// LAST_VALUE and NTH_VALUE read a row of the frame, and are NULL when the frame lacks it.
/// NTILE deals the sorted partition into buckets whose sizes differ by at most one, larger
/// first. Rows that tie on every ordering key are peers and receive the same value, except
/// from ROW_NUMBER and NTILE, which take them in input order.
// ponytail: partitions are found by pairwise comparison and an aggregate is
// recomputed for every peer group or framed row, so a large partition costs quadratic charged work.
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
            let ranking = matches!(
                window.kind.as_str(),
                "ROW_NUMBER" | "RANK" | "DENSE_RANK" | "PERCENT_RANK" | "CUME_DIST" | "NTILE"
            );
            let navigation = matches!(window.kind.as_str(), "LAG" | "LEAD");
            let positional = matches!(
                window.kind.as_str(),
                "FIRST_VALUE" | "LAST_VALUE" | "NTH_VALUE"
            );
            let sorted: Vec<LabeledRow> = if ranking {
                Vec::new()
            } else {
                members.iter().map(|(row, _)| row.clone()).collect()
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
            let total = members.len();
            // Peer groups of the sorted partition, as `[start, end)` row ranges.
            let mut ranges: Vec<(usize, usize)> = Vec::new();
            let mut start = 0;
            while start < total {
                // Without ORDER BY every row of the partition is a peer of every other.
                let mut end = if specs.is_empty() { total } else { start + 1 };
                while end < total && peers(&members[start].1, &members[end].1)? {
                    tx.charge(1)?;
                    end += 1;
                }
                ranges.push((start, end));
                start = end;
            }
            // The rows `[low, high)` of the sorted partition that a row at `position` in
            // peer group `group` sees.
            let frame = |position: usize, group: usize| {
                let (start, end) = ranges[group];
                let Some((first, last)) = window.frame else {
                    return (0, end);
                };
                let (low, high) = match window.units {
                    ast::WindowFrameUnits::Rows => {
                        // Row offsets from the current row, clamped to the partition.
                        let edge = |offset: i64| {
                            (position as i64 + offset).clamp(0, total as i64) as usize
                        };
                        (
                            first.map_or(0, edge),
                            last.map_or(total, |offset| edge(offset + 1)),
                        )
                    }
                    // CURRENT ROW means the row's whole peer group.
                    ast::WindowFrameUnits::Range => {
                        (first.map_or(0, |_| start), last.map_or(total, |_| end))
                    }
                    // Offsets count peer groups; past either end is the partition's edge.
                    ast::WindowFrameUnits::Groups => {
                        let at = |offset: i64, pick: fn(&(usize, usize)) -> usize| {
                            match usize::try_from(group as i64 + offset) {
                                Ok(index) => ranges.get(index).map_or(total, pick),
                                Err(_) => 0,
                            }
                        };
                        (
                            first.map_or(0, |offset| at(offset, |range| range.0)),
                            last.map_or(total, |offset| at(offset, |range| range.1)),
                        )
                    }
                };
                (low, high.max(low))
            };
            for (group, &(start, end)) in ranges.iter().enumerate() {
                let groups = group as i64 + 1;
                // The default frame ends at the last peer, so peers share one value.
                let shared = if ranking || navigation || positional || window.frame.is_some() {
                    None
                } else {
                    Some(aggregate_value(
                        tx,
                        &sorted[..end],
                        &aggregate,
                        params,
                        provenance,
                    )?)
                };
                for position in start..end {
                    let value = match (window.kind.as_str(), &shared, window.frame) {
                        ("ROW_NUMBER", ..) => {
                            Datum::derived(Value::Int(position as i64 + 1), [provenance])
                        }
                        ("RANK", ..) => Datum::derived(Value::Int(start as i64 + 1), [provenance]),
                        ("DENSE_RANK", ..) => Datum::derived(Value::Int(groups), [provenance]),
                        // Rows ranked before this one, and rows up to its last peer, as
                        // fractions of the partition.
                        ("PERCENT_RANK", ..) => Datum::derived(
                            Value::Float(if total == 1 {
                                0.0
                            } else {
                                start as f64 / (total - 1) as f64
                            }),
                            [provenance],
                        ),
                        ("CUME_DIST", ..) => {
                            Datum::derived(Value::Float(end as f64 / total as f64), [provenance])
                        }
                        ("NTILE", ..) => {
                            // The first `total % buckets` buckets hold one row more.
                            let (size, larger) = (total / window.offset, total % window.offset);
                            let boundary = larger * (size + 1);
                            let bucket = if position < boundary {
                                position / (size + 1)
                            } else {
                                larger + (position - boundary) / size
                            };
                            Datum::derived(Value::Int(bucket as i64 + 1), [provenance])
                        }
                        ("FIRST_VALUE" | "LAST_VALUE" | "NTH_VALUE", ..) => {
                            let (low, high) = frame(position, group);
                            let row = match window.kind.as_str() {
                                "FIRST_VALUE" => Some(low),
                                "LAST_VALUE" => high.checked_sub(1),
                                _ => low.checked_add(window.offset - 1),
                            }
                            .filter(|row| (low..high).contains(row));
                            match (row, &window.argument) {
                                (Some(row), Some(argument)) => {
                                    let found = tx.evaluate(argument, &sorted[row], params)?;
                                    Datum::derived(
                                        found.value().clone(),
                                        [found.provenance(), provenance],
                                    )
                                }
                                // A frame without that row.
                                _ => Datum::derived(Value::Null, [provenance]),
                            }
                        }
                        ("LAG" | "LEAD", ..) => {
                            let target = if window.kind == "LAG" {
                                position.checked_sub(window.offset)
                            } else {
                                position
                                    .checked_add(window.offset)
                                    .filter(|row| *row < total)
                            };
                            let found = match (target, &window.argument, &window.default) {
                                (Some(row), Some(argument), _) => {
                                    tx.evaluate(argument, &sorted[row], params)?
                                }
                                (None, _, Some(default)) => {
                                    tx.evaluate(default, &sorted[position], params)?
                                }
                                _ => Datum::input(Value::Null),
                            };
                            Datum::derived(found.value().clone(), [found.provenance(), provenance])
                        }
                        (_, Some(shared), _) => shared.clone(),
                        (_, None, Some(_)) => {
                            let (low, high) = frame(position, group);
                            aggregate_value(tx, &sorted[low..high], &aggregate, params, provenance)?
                        }
                        (_, None, None) => return Err(Error::Corruption),
                    };
                    tx.charge(1)?;
                    members[position]
                        .0
                        .fields
                        .insert(window.column.clone(), value);
                }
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
