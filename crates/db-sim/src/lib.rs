//! Independent reference semantics and reproducible schedules for small histories.
//!
//! This checker enumerates serial executions rather than sharing the production
//! transaction conflict algorithm. Exhausting its work bound is inconclusive.

use std::collections::{BTreeMap, BTreeSet};

pub type State = BTreeMap<String, i64>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    Read {
        key: String,
        observed: Option<i64>,
    },
    /// Lower bound is inclusive; upper bound is exclusive. Limit follows order.
    Scan {
        start: Option<String>,
        end: Option<String>,
        limit: Option<usize>,
        observed: Vec<(String, i64)>,
    },
    Write {
        key: String,
        value: Option<i64>,
    },
    CompareAndSet {
        key: String,
        expected: Option<i64>,
        replacement: Option<i64>,
        applied: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transaction {
    pub id: u64,
    pub started: u64,
    pub finished: u64,
    pub committed: bool,
    pub operations: Vec<Operation>,
}

#[derive(Clone, Debug, Default)]
pub struct History {
    pub initial: State,
    pub transactions: Vec<Transaction>,
    pub final_state: Option<State>,
}

#[derive(Clone, Copy, Debug)]
pub struct CheckOptions {
    /// Real-time order applies when one transaction finishes before another starts.
    pub strict: bool,
    pub max_states: usize,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self {
            strict: false,
            max_states: 1_000_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckResult {
    Serializable { order: Vec<u64>, explored: usize },
    NotSerializable { explored: usize },
    Inconclusive { explored: usize },
    InvalidHistory(&'static str),
}

/// Check every committed transaction, including its own intermediate writes.
/// Aborted transactions contribute no state and are excluded from the witness.
/// Resolve unknown commit outcomes before constructing the history.
pub fn check(history: &History, options: CheckOptions) -> CheckResult {
    let mut ids = BTreeSet::new();
    for transaction in &history.transactions {
        if !ids.insert(transaction.id) {
            return CheckResult::InvalidHistory("duplicate transaction id");
        }
        if transaction.finished < transaction.started {
            return CheckResult::InvalidHistory("transaction finishes before it starts");
        }
    }
    let transactions: Vec<_> = history
        .transactions
        .iter()
        .filter(|transaction| transaction.committed)
        .collect();
    let mut search = Search {
        transactions: &transactions,
        final_state: history.final_state.as_ref(),
        options,
        explored: 0,
        exhausted: false,
    };
    let mut remaining = vec![true; transactions.len()];
    let mut order = Vec::with_capacity(transactions.len());
    if search.visit(&history.initial, &mut remaining, &mut order) {
        CheckResult::Serializable {
            order,
            explored: search.explored,
        }
    } else if search.exhausted {
        CheckResult::Inconclusive {
            explored: search.explored,
        }
    } else {
        CheckResult::NotSerializable {
            explored: search.explored,
        }
    }
}

struct Search<'a> {
    transactions: &'a [&'a Transaction],
    final_state: Option<&'a State>,
    options: CheckOptions,
    explored: usize,
    exhausted: bool,
}

impl Search<'_> {
    fn visit(&mut self, state: &State, remaining: &mut [bool], order: &mut Vec<u64>) -> bool {
        if self.explored >= self.options.max_states {
            self.exhausted = true;
            return false;
        }
        self.explored += 1;
        if order.len() == self.transactions.len() {
            return self.final_state.is_none_or(|expected| expected == state);
        }
        for index in 0..self.transactions.len() {
            if !remaining[index] || !self.predecessors_complete(index, remaining) {
                continue;
            }
            let transaction = self.transactions[index];
            if let Some(next) = replay(state, &transaction.operations) {
                remaining[index] = false;
                order.push(transaction.id);
                if self.visit(&next, remaining, order) {
                    return true;
                }
                order.pop();
                remaining[index] = true;
            }
            if self.exhausted {
                return false;
            }
        }
        false
    }

    fn predecessors_complete(&self, index: usize, remaining: &[bool]) -> bool {
        !self.options.strict
            || self.transactions.iter().enumerate().all(|(other, prior)| {
                !remaining[other]
                    || prior.finished >= self.transactions[index].started
                    || other == index
            })
    }
}

/// Independent sequential reference implementation. No core code is called.
pub fn replay(initial: &State, operations: &[Operation]) -> Option<State> {
    let mut state = initial.clone();
    for operation in operations {
        match operation {
            Operation::Read { key, observed } => {
                if state.get(key).copied() != *observed {
                    return None;
                }
            }
            Operation::Scan {
                start,
                end,
                limit,
                observed,
            } => {
                let actual: Vec<_> = state
                    .iter()
                    .filter(|(key, _)| {
                        start.as_ref().is_none_or(|start| *key >= start)
                            && end.as_ref().is_none_or(|end| *key < end)
                    })
                    .take(limit.unwrap_or(usize::MAX))
                    .map(|(key, value)| (key.clone(), *value))
                    .collect();
                if &actual != observed {
                    return None;
                }
            }
            Operation::Write { key, value } => write(&mut state, key, *value),
            Operation::CompareAndSet {
                key,
                expected,
                replacement,
                applied,
            } => {
                if (state.get(key).copied() == *expected) != *applied {
                    return None;
                }
                if *applied {
                    write(&mut state, key, *replacement);
                }
            }
        }
    }
    Some(state)
}

fn write(state: &mut State, key: &str, value: Option<i64>) {
    match value {
        Some(value) => {
            state.insert(key.to_owned(), value);
        }
        None => {
            state.remove(key);
        }
    }
}

/// Stable xorshift64* stream for replayable tests, never for cryptography.
#[derive(Clone, Debug)]
pub struct Seeded {
    state: u64,
}

impl Seeded {
    pub fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9e37_79b9_7f4a_7c15
            } else {
                seed
            },
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        self.state.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub fn choose(&mut self, count: usize) -> usize {
        assert!(count > 0, "cannot choose from an empty set");
        (self.next_u64() % count as u64) as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub actor: usize,
    pub operation: usize,
}

/// Produce a deterministic interleaving that preserves each actor's order.
pub fn schedule(lengths: &[usize], seed: u64) -> Vec<Step> {
    let mut random = Seeded::new(seed);
    let mut positions = vec![0; lengths.len()];
    let mut steps = Vec::new();
    loop {
        let runnable: Vec<_> = lengths
            .iter()
            .enumerate()
            .filter_map(|(actor, length)| (positions[actor] < *length).then_some(actor))
            .collect();
        if runnable.is_empty() {
            break;
        }
        let actor = runnable[random.choose(runnable.len())];
        steps.push(Step {
            actor,
            operation: positions[actor],
        });
        positions[actor] += 1;
    }
    steps
}

#[cfg(test)]
mod storage_tests;

#[cfg(test)]
mod core_tests;

#[cfg(test)]
mod fuzz_tests;

#[cfg(test)]
mod large_fixture;

#[cfg(test)]
mod tests {
    use super::*;

    fn read(key: &str, observed: Option<i64>) -> Operation {
        Operation::Read {
            key: key.into(),
            observed,
        }
    }

    fn put(key: &str, value: i64) -> Operation {
        Operation::Write {
            key: key.into(),
            value: Some(value),
        }
    }

    fn transaction(id: u64, operations: Vec<Operation>) -> Transaction {
        Transaction {
            id,
            started: 0,
            finished: 10,
            committed: true,
            operations,
        }
    }

    fn accepts(history: &History) -> bool {
        matches!(
            check(history, CheckOptions::default()),
            CheckResult::Serializable { .. }
        )
    }

    #[test]
    fn own_writes_and_aborted_effects_use_sequential_semantics() {
        let mut aborted = transaction(2, vec![put("x", 99)]);
        aborted.committed = false;
        let history = History {
            transactions: vec![
                transaction(1, vec![read("x", None), put("x", 1), read("x", Some(1))]),
                aborted,
                transaction(3, vec![read("x", Some(1))]),
            ],
            final_state: Some(State::from([("x".into(), 1)])),
            ..History::default()
        };
        assert!(accepts(&history));
    }

    #[test]
    fn write_skew_and_absent_key_cycles_are_rejected() {
        for seed in 1..=100 {
            let mut random = Seeded::new(seed);
            let initial = State::from([("a".into(), 1), ("b".into(), 1)]);
            let mut transactions = vec![
                transaction(1, vec![read("a", Some(1)), put("b", 0)]),
                transaction(2, vec![read("b", Some(1)), put("a", 0)]),
            ];
            if random.choose(2) == 0 {
                transactions.reverse();
            }
            assert!(
                !accepts(&History {
                    initial,
                    transactions,
                    final_state: None
                }),
                "seed {seed}"
            );
            assert!(
                !accepts(&History {
                    transactions: vec![
                        transaction(1, vec![read("x", None), put("y", seed as i64)]),
                        transaction(2, vec![read("y", None), put("x", seed as i64)]),
                    ],
                    ..History::default()
                }),
                "absent-key seed {seed}"
            );
        }
    }

    #[test]
    fn phantom_cycle_is_rejected_even_when_scan_is_empty() {
        let scan = Operation::Scan {
            start: Some("a".into()),
            end: Some("b".into()),
            limit: Some(10),
            observed: vec![],
        };
        let history = History {
            transactions: vec![
                transaction(1, vec![scan, put("marker", 1)]),
                transaction(2, vec![read("marker", None), put("apple", 2)]),
            ],
            ..History::default()
        };
        assert!(!accepts(&history));
    }

    #[test]
    fn compare_and_set_has_one_serial_winner() {
        let cas = || Operation::CompareAndSet {
            key: "x".into(),
            expected: None,
            replacement: Some(1),
            applied: true,
        };
        assert!(!accepts(&History {
            transactions: vec![transaction(1, vec![cas()]), transaction(2, vec![cas()])],
            ..History::default()
        }));
    }

    #[test]
    fn lost_updates_and_wrong_final_state_are_rejected() {
        let history = History {
            initial: State::from([("counter".into(), 1)]),
            transactions: vec![
                transaction(1, vec![read("counter", Some(1)), put("counter", 2)]),
                transaction(2, vec![read("counter", Some(1)), put("counter", 2)]),
            ],
            final_state: Some(State::from([("counter".into(), 2)])),
        };
        assert!(!accepts(&history));
        let history = History {
            transactions: vec![transaction(1, vec![put("counter", 1)])],
            final_state: Some(State::from([("counter".into(), 2)])),
            ..History::default()
        };
        assert!(!accepts(&history));
    }

    #[test]
    fn malformed_history_is_not_treated_as_a_serialization_failure() {
        let transaction = transaction(1, vec![]);
        let duplicate = History {
            transactions: vec![transaction.clone(), transaction],
            ..History::default()
        };
        assert_eq!(
            check(&duplicate, CheckOptions::default()),
            CheckResult::InvalidHistory("duplicate transaction id")
        );
    }

    #[test]
    fn real_time_order_is_optional_and_enforced_when_requested() {
        let mut first = transaction(1, vec![read("x", None)]);
        first.started = 20;
        first.finished = 30;
        let mut second = transaction(2, vec![put("x", 1)]);
        second.started = 0;
        second.finished = 10;
        let history = History {
            transactions: vec![first, second],
            ..History::default()
        };
        assert!(accepts(&history));
        assert!(matches!(
            check(
                &history,
                CheckOptions {
                    strict: true,
                    ..CheckOptions::default()
                }
            ),
            CheckResult::NotSerializable { .. }
        ));
    }

    #[test]
    fn exhausted_search_never_claims_correctness() {
        let history = History {
            transactions: vec![transaction(1, vec![put("x", 1)])],
            ..History::default()
        };
        assert_eq!(
            check(
                &history,
                CheckOptions {
                    max_states: 0,
                    ..CheckOptions::default()
                }
            ),
            CheckResult::Inconclusive { explored: 0 }
        );
    }

    #[test]
    fn schedule_is_reproducible_and_preserves_program_order() {
        for seed in 0..100 {
            let steps = schedule(&[4, 0, 7, 3], seed);
            assert_eq!(steps, schedule(&[4, 0, 7, 3], seed));
            let mut counts = [0; 4];
            for step in steps {
                assert_eq!(step.operation, counts[step.actor]);
                counts[step.actor] += 1;
            }
            assert_eq!(counts, [4, 0, 7, 3]);
        }
    }
}

#[cfg(test)]
mod outbox_tests;

#[cfg(test)]
mod mutation_histories;

#[cfg(test)]
mod json_schema_vectors;

#[cfg(test)]
mod core_recovery_tests;

#[cfg(test)]
mod crash_model_tests;

#[cfg(test)]
mod wide_histories;

#[cfg(test)]
mod index_lifecycle_tests;
