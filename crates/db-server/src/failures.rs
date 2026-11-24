//! Authentication failures before admission, counted by source network instead of audited
//! one by one. A peer that cannot authenticate must not be able to drive durable writes, so
//! each network's failures become one audit event per window, and a source address that keeps
//! failing has its new connections refused before any TLS work. Refusal is per address (an
//! IPv6 /64), never per network or from the shared tally, so failures from one host cannot
//! shut out its neighbours, and filling the tables cannot shut out anyone.
//!
//! Memory is bounded: networks past `NETWORKS` share one tally. A live tally is never
//! evicted, since that would drop failures that have not been audited yet.

use std::{
    collections::BTreeMap,
    net::IpAddr,
    time::{Duration, Instant},
};

pub(crate) const WINDOW: Duration = Duration::from_secs(60);
/// Failed handshakes from one source address in one window before its new connections are
/// refused until the window ends.
pub(crate) const REFUSE_AFTER: u64 = 256;
/// Networks tallied one by one; the rest share one tally. Also the size of the address table.
const NETWORKS: usize = 4096;

/// The failures of one network (or of every network past the table) in one window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tally {
    /// `None` for the shared tally of networks that did not fit.
    pub(crate) network: Option<IpAddr>,
    pub(crate) count: u64,
    pub(crate) first_unix: u64,
    pub(crate) last_unix: u64,
    started: Instant,
}

impl Tally {
    fn new(network: Option<IpAddr>, now: Instant, unix: u64) -> Self {
        Self {
            network,
            count: 0,
            first_unix: unix,
            last_unix: unix,
            started: now,
        }
    }

    fn ended(&self, now: Instant) -> bool {
        now.duration_since(self.started) >= WINDOW
    }

    /// The audit event's detail: fixed metadata, never anything the peer sent.
    pub(crate) fn detail(&self) -> String {
        let network = match self.network {
            Some(IpAddr::V4(v4)) => format!("{v4}/16"),
            Some(IpAddr::V6(v6)) => format!("{v6}/32"),
            None => "other".into(),
        };
        format!(
            "network={network} count={} first={} last={}",
            self.count, self.first_unix, self.last_unix
        )
    }
}

/// The IPv4 /16 or IPv6 /32 a peer belongs to. An IPv4 address carried inside IPv6 is that
/// IPv4 address.
/// The address a refusal applies to: an IPv4 address, or the IPv6 /64 its holder has whole.
fn address(peer: IpAddr) -> IpAddr {
    match peer.to_canonical() {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & (u128::MAX << 64)).into()),
    }
}

pub(crate) fn network(peer: IpAddr) -> IpAddr {
    match peer.to_canonical() {
        IpAddr::V4(v4) => IpAddr::V4((u32::from(v4) & 0xffff_0000).into()),
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & (u128::MAX << 96)).into()),
    }
}

#[derive(Default)]
pub(crate) struct Failures {
    networks: BTreeMap<IpAddr, Tally>,
    rest: Option<Tally>,
    /// Failures by source address in the current window, only to decide refusals. A full
    /// table drops ended windows first, then the address with the fewest failures, so the
    /// heaviest sources stay tracked however many addresses an attacker spreads over.
    addresses: BTreeMap<IpAddr, (Instant, u64)>,
}

impl Failures {
    /// Counts one failure. A tally whose window had ended is handed back to be audited,
    /// and counting starts again.
    pub(crate) fn record(&mut self, peer: IpAddr, now: Instant, unix: u64) -> Option<Tally> {
        self.count_address(peer, now);
        let key = network(peer);
        let fits = self.networks.len() < NETWORKS || self.networks.contains_key(&key);
        let (slot, network) = if fits {
            (
                self.networks
                    .entry(key)
                    .or_insert_with(|| Tally::new(Some(key), now, unix)),
                Some(key),
            )
        } else {
            (
                self.rest.get_or_insert_with(|| Tally::new(None, now, unix)),
                None,
            )
        };
        let ended = slot
            .ended(now)
            .then(|| std::mem::replace(slot, Tally::new(network, now, unix)));
        slot.count += 1;
        slot.last_unix = unix;
        ended.filter(|t| t.count > 0)
    }

    fn count_address(&mut self, peer: IpAddr, now: Instant) {
        let key = address(peer);
        if self.addresses.len() >= NETWORKS && !self.addresses.contains_key(&key) {
            self.addresses
                .retain(|_, (started, _)| now.duration_since(*started) < WINDOW);
            if self.addresses.len() >= NETWORKS {
                // ponytail: a linear scan, only while the table is full and every window live.
                let lightest = self
                    .addresses
                    .iter()
                    .min_by_key(|(_, (_, count))| *count)
                    .map(|(key, _)| *key);
                if let Some(lightest) = lightest {
                    self.addresses.remove(&lightest);
                }
            }
        }
        let seen = self.addresses.entry(key).or_insert((now, 0));
        if now.duration_since(seen.0) >= WINDOW {
            *seen = (now, 0);
        }
        seen.1 += 1;
    }

    /// Whether new connections from `peer` are refused before TLS: that address itself has
    /// failed `REFUSE_AFTER` times in the current window.
    pub(crate) fn refuses(&self, peer: IpAddr, now: Instant) -> bool {
        self.addresses
            .get(&address(peer))
            .is_some_and(|(started, count)| {
                now.duration_since(*started) < WINDOW && *count >= REFUSE_AFTER
            })
    }

    /// Removes and returns every tally whose window has ended, freeing its place.
    pub(crate) fn due(&mut self, now: Instant) -> Vec<Tally> {
        let ended: Vec<_> = self
            .networks
            .iter()
            .filter(|(_, t)| t.ended(now))
            .map(|(k, _)| *k)
            .collect();
        let mut due: Vec<_> = ended
            .into_iter()
            .filter_map(|k| self.networks.remove(&k))
            .collect();
        if self.rest.as_ref().is_some_and(|t| t.ended(now)) {
            due.extend(self.rest.take());
        }
        due
    }

    /// Every tally, ended or not: what remains to audit at shutdown.
    pub(crate) fn drain(&mut self) -> Vec<Tally> {
        let mut all: Vec<_> = std::mem::take(&mut self.networks).into_values().collect();
        all.extend(self.rest.take());
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn one_network_flooding_becomes_one_tally_and_only_the_failing_address_is_refused() {
        let mut failures = Failures::default();
        let start = Instant::now();
        for n in 0..10_000u32 {
            // Most failures come from one host; the rest are spread over its /16.
            let address = if n % 10 == 0 {
                IpAddr::V4((0x0a00_0000 | (n & 0xffff)).into())
            } else {
                peer("10.0.200.1")
            };
            assert_eq!(failures.record(address, start, 100), None);
        }
        assert!(failures.refuses(peer("10.0.200.1"), start));
        assert!(
            !failures.refuses(peer("10.0.200.2"), start),
            "a neighbour in the same /16 is not shut out"
        );
        assert!(!failures.refuses(peer("10.1.0.1"), start));
        let later = start + WINDOW;
        assert!(!failures.refuses(peer("10.0.200.1"), later));
        let due = failures.due(later);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].count, 10_000);
        assert_eq!(
            due[0].detail(),
            "network=10.0.0.0/16 count=10000 first=100 last=100"
        );
        assert!(failures.due(later).is_empty());
    }

    #[test]
    fn a_failure_after_its_window_hands_back_the_ended_tally() {
        let mut failures = Failures::default();
        let start = Instant::now();
        failures.record(peer("192.168.1.1"), start, 1);
        failures.record(peer("192.168.9.9"), start, 2);
        let ended = failures
            .record(peer("192.168.1.1"), start + WINDOW, 70)
            .unwrap();
        assert_eq!((ended.count, ended.first_unix, ended.last_unix), (2, 1, 2));
        assert_eq!(failures.drain()[0].count, 1);
    }

    #[test]
    fn networks_past_the_table_share_one_tally_and_live_ones_stay() {
        let mut failures = Failures::default();
        let now = Instant::now();
        for n in 0..NETWORKS as u32 + 10 {
            failures.record(IpAddr::V4((n << 16).into()), now, 0);
        }
        assert_eq!(failures.networks.len(), NETWORKS);
        assert_eq!(failures.rest.as_ref().unwrap().count, 10);
        // The shared tally never refuses anyone; a full address table still tracks heavy sources.
        for _ in 0..REFUSE_AFTER * 2 {
            failures.record(peer("203.0.113.9"), now, 0);
        }
        assert!(failures.rest.as_ref().unwrap().count > REFUSE_AFTER);
        assert!(!failures.refuses(peer("198.51.100.1"), now));
        assert!(
            failures.refuses(peer("203.0.113.9"), now),
            "a heavy source arriving at a full table displaces a light one and is tracked"
        );
        let v6 = peer("2001:db8:1:2::1");
        assert_eq!(network(v6), peer("2001:db8::"));
        assert_eq!(network(peer("::ffff:10.0.3.4")), peer("10.0.0.0"));
    }
}
