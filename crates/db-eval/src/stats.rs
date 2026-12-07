use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Error,
    Timeout,
    Conflict,
    Unknown,
    Invalid,
    ResourceLimit,
    Denied,
    Busy,
}
impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
            Self::Timeout => "timeout",
            Self::Conflict => "conflict",
            Self::Unknown => "unknown",
            Self::Invalid => "invalid",
            Self::ResourceLimit => "resource_limit",
            Self::Denied => "denied",
            Self::Busy => "busy",
        }
    }
}
#[derive(Debug, Serialize)]
pub struct Sample {
    pub worker: usize,
    pub iteration: usize,
    pub scheduled_ns: u64,
    pub started_ns: u64,
    pub finished_ns: u64,
    pub outcome: Outcome,
}
impl Sample {
    pub fn service(&self) -> u64 {
        self.finished_ns.saturating_sub(self.started_ns)
    }
    pub fn response(&self) -> u64 {
        self.finished_ns.saturating_sub(self.scheduled_ns)
    }
}
#[derive(Debug, Serialize)]
pub struct Distribution {
    pub samples: usize,
    pub p50_ns: Option<u64>,
    pub p95_ns: Option<u64>,
    pub p99_ns: Option<u64>,
    pub max_ns: Option<u64>,
}
pub fn distribution(mut samples: Vec<u64>) -> Distribution {
    samples.sort_unstable();
    let rank = |percent: usize| {
        samples
            .get((samples.len() * percent).div_ceil(100).saturating_sub(1))
            .copied()
    };
    Distribution {
        samples: samples.len(),
        p50_ns: rank(50),
        p95_ns: rank(95),
        p99_ns: rank(99),
        max_ns: samples.last().copied(),
    }
}
#[derive(Debug, Serialize)]
pub struct Summary {
    pub attempted: usize,
    pub successful: usize,
    pub outcomes: BTreeMap<String, usize>,
    pub elapsed_seconds: f64,
    pub successful_ops_per_second: f64,
    pub service_all_attempts: Distribution,
    pub response_all_attempts: Distribution,
    pub response_successful: Distribution,
    pub eligible_for_comparison: bool,
    pub retry_count: Option<usize>,
}
pub fn summarize(samples: &[Sample], elapsed_seconds: f64, validation_passed: bool) -> Summary {
    let mut outcomes = BTreeMap::new();
    for sample in samples {
        *outcomes.entry(sample.outcome.name().into()).or_insert(0) += 1;
    }
    let successful = samples.iter().filter(|s| s.outcome == Outcome::Ok).count();
    Summary {
        attempted: samples.len(),
        successful,
        outcomes,
        elapsed_seconds,
        successful_ops_per_second: if elapsed_seconds > 0.0 {
            successful as f64 / elapsed_seconds
        } else {
            0.0
        },
        service_all_attempts: distribution(samples.iter().map(Sample::service).collect()),
        response_all_attempts: distribution(samples.iter().map(Sample::response).collect()),
        response_successful: distribution(
            samples
                .iter()
                .filter(|s| s.outcome == Outcome::Ok)
                .map(Sample::response)
                .collect(),
        ),
        eligible_for_comparison: validation_passed
            && !samples.is_empty()
            && successful == samples.len(),
        // The Unified DB SDK can retry internally. Do not fabricate an observable count.
        retry_count: None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nearest_rank_empty_and_small_samples() {
        assert_eq!(distribution(vec![]).p99_ns, None);
        assert_eq!(distribution(vec![7]).p95_ns, Some(7));
        let d = distribution((1..=100).rev().collect());
        assert_eq!(
            (d.p50_ns, d.p95_ns, d.p99_ns, d.max_ns),
            (Some(50), Some(95), Some(99), Some(100))
        );
    }
    #[test]
    fn failures_and_queueing_cannot_disappear_from_report() {
        let samples = vec![
            Sample {
                worker: 0,
                iteration: 0,
                scheduled_ns: 10,
                started_ns: 80,
                finished_ns: 100,
                outcome: Outcome::Ok,
            },
            Sample {
                worker: 0,
                iteration: 1,
                scheduled_ns: 20,
                started_ns: 100,
                finished_ns: 120,
                outcome: Outcome::Unknown,
            },
        ];
        let s = summarize(&samples, 1.0, true);
        assert_eq!((s.attempted, s.successful), (2, 1));
        assert_eq!(s.outcomes["unknown"], 1);
        assert_eq!(s.response_all_attempts.max_ns, Some(100));
        assert_eq!(s.service_all_attempts.max_ns, Some(20));
        assert!(!s.eligible_for_comparison);
        assert!(!summarize(&samples[..1], 1.0, false).eligible_for_comparison);
    }
}
