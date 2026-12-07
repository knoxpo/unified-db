//! The existing search probe's corpus and query vocabulary, shared by all adapters.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const BATCH: usize = 1000;
pub const QUERY_COUNT: usize = 300;
pub const OPERATION_SEED: u64 = 0x9e37_79b9_7f4a_7c15;
const VOCABULARY: usize = 5000;

pub struct Random(pub u64);
impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn rank(&mut self) -> usize {
        let unit = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        ((VOCABULARY as f64).powf(unit) as usize).clamp(1, VOCABULARY) - 1
    }
}
pub fn worker_key(random: &mut Random, rows: usize, clients: usize, worker: usize) -> usize {
    let own_keys = (rows - 1 - worker) / clients + 1;
    (random.next() as usize % own_keys) * clients + worker
}
pub fn word(rank: usize) -> String {
    const C: &[u8] = b"bcdfghjklmnprstvwxyz";
    const V: &[u8] = b"aeiou";
    let mut code = rank * 197 % 1_000_000;
    let mut text = String::with_capacity(6);
    for _ in 0..3 {
        let syllable = code % 100;
        code /= 100;
        text.push(C[syllable / 5] as char);
        text.push(V[syllable % 5] as char);
    }
    text
}
pub fn document(id: usize) -> Value {
    let mut random = Random(0x9e37_79b9_7f4a_7c15 ^ (id as u64 + 1).wrapping_mul(0xbf58_476d));
    let mut field = |n| {
        (0..n)
            .map(|_| word(random.rank()))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let title = field(4);
    let body = field(30);
    json!({"id": id, "title": title, "body": body,
        "category": format!("cat{:02}", random.next() % 20), "price": random.next() % 1000})
}
pub fn payload(id: usize) -> String {
    format!("{id:010}:{}", "v".repeat(410))
}
pub fn digest(rows: usize, search: bool, volatile: bool) -> String {
    let mut hash = Sha256::new();
    for id in 0..rows {
        let value = if search {
            document(id)
        } else if volatile {
            json!({"id":id,"body":format!("{}:0",payload(id))})
        } else {
            json!({"id":id,"grp":id/10,"code":format!("c{id:010}"),"body":format!("{}:0",payload(id))})
        };
        let bytes = value.to_string();
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes.as_bytes());
    }
    format!("{:x}", hash.finalize())
}
#[derive(Clone)]
pub struct Query {
    pub text: String,
    pub meili: Option<String>,
    pub category: Option<String>,
    pub facet: bool,
}
pub const SEARCH_NAMES: [&str; 9] = [
    "common", "rare", "and", "or", "prefix", "typo", "phrase", "filter", "facet",
];
pub fn query(shape: &str, n: usize, rows: usize) -> Query {
    // Each operation selects the same query on every engine; independent of worker timing.
    let n = n % QUERY_COUNT;
    let mut random = Random(42 + n as u64);
    let common = word(10 + n % 30);
    let rare = word(2500 + random.next() as usize % 2000);
    let a = word(40 + n % 60);
    let b = word(100 + random.next() as usize % 200);
    let source = document(random.next() as usize % rows);
    let phrase = source["title"]
        .as_str()
        .unwrap()
        .split(' ')
        .skip(1)
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    let middle = word(300 + random.next() as usize % 700);
    let mut typo = middle.clone().into_bytes();
    typo[3] = if typo[3] == b'q' { b'j' } else { b'q' };
    let typo = String::from_utf8(typo).unwrap();
    let (text, meili) = match shape {
        "rare" => (rare.clone(), Some(rare)),
        "and" => (format!("{a} AND {b}"), Some(format!("{a} {b}"))),
        "or" => (format!("{a} OR {b}"), None),
        "prefix" => (format!("{}*", &middle[..4]), Some(middle[..4].into())),
        "typo" => (format!("{typo}~1"), Some(typo)),
        "phrase" => (format!("\"{phrase}\""), Some(format!("\"{phrase}\""))),
        _ => (common.clone(), Some(common)),
    };
    Query {
        text,
        meili,
        category: (shape == "filter").then(|| format!("cat{:02}", n % 20)),
        facet: shape == "facet",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worker_keys_cover_non_divisible_fixtures_without_overlapping_owners() {
        let (rows, clients) = (103, 32);
        let mut all = std::collections::BTreeSet::new();
        for worker in 0..clients {
            let mut random = Random(OPERATION_SEED ^ worker as u64);
            for _ in 0..1000 {
                let id = worker_key(&mut random, rows, clients, worker);
                assert!(id < rows);
                assert_eq!(id % clients, worker);
                all.insert(id);
            }
        }
        assert_eq!(all.len(), rows);
    }
    #[test]
    fn fixtures_and_query_stream_are_deterministic_and_bounded() {
        assert_eq!(document(42), document(42));
        assert_ne!(document(42), document(43));
        assert_eq!(document(0)["body"].as_str().unwrap().split(' ').count(), 30);
        assert_eq!(digest(8, true, false), digest(8, true, false));
        assert_ne!(digest(8, true, false), digest(9, true, false));
        assert_ne!(digest(8, false, false), digest(8, false, true));
        for name in SEARCH_NAMES {
            assert_eq!(query(name, 7, 100).text, query(name, 307, 100).text);
        }
        assert!(query("or", 0, 100).meili.is_none());
        assert_eq!(payload(7).len(), 421);
        assert_eq!(
            (0..VOCABULARY)
                .map(word)
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            VOCABULARY
        );
    }
}
