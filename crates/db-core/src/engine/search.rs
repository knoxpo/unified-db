//! Structured search: a text query narrowed by filters, with facet counts, ordering and
//! paging computed over the caller's authorized matches.
use super::*;

/// A condition on a readable column. Filters narrow the result; they never change the
/// statistics the text query is scored with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SearchFilter {
    Equals {
        field: String,
        value: Value,
    },
    In {
        field: String,
        values: Vec<Value>,
    },
    /// Bounds are `(value, inclusive)`.
    Range {
        field: String,
        #[serde(default)]
        lower: Option<(Value, bool)>,
        #[serde(default)]
        upper: Option<(Value, bool)>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SearchFacet {
    /// The most frequent values of a column; array columns count each element.
    Terms { field: String, size: usize },
    /// Counts for the half-open ranges between consecutive ascending bounds.
    Ranges { field: String, bounds: Vec<Value> },
    /// Counts per fixed-width bucket of an integer or timestamp column. A bucket starts at
    /// a multiple of `interval`, given in the column's own unit, and only buckets that
    /// hold a match are returned, ascending.
    Histogram { field: String, interval: i64 },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub enum SearchSort {
    /// Best score first, then primary key.
    #[default]
    Score,
    /// Column value, NULLs last, then primary key.
    Field { field: String, descending: bool },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchRequest {
    pub table: String,
    pub index: String,
    pub query: String,
    #[serde(default)]
    pub filters: Vec<SearchFilter>,
    #[serde(default)]
    pub facets: Vec<SearchFacet>,
    #[serde(default)]
    pub sort: SearchSort,
    #[serde(default)]
    pub offset: usize,
    pub limit: usize,
    /// Continue after the hit with this primary key instead of counting an offset.
    #[serde(default)]
    pub after: Option<Key>,
    /// Indexed text fields whose matching words should be located in each returned hit.
    #[serde(default)]
    pub highlight: Vec<String>,
    /// Columns to summarize over the matches: count, minimum, maximum and sum.
    #[serde(default)]
    pub stats: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FacetBucket {
    /// The counted value, or the lower bound of a range bucket.
    pub value: Value,
    /// The exclusive upper bound of a range bucket.
    #[serde(default)]
    pub upper: Option<Value>,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FacetResult {
    pub field: String,
    pub buckets: Vec<FacetBucket>,
    /// Distinct values beyond the requested size, for term facets.
    pub other_values: u64,
}

/// Where the query's words occur in one field of a hit, as `(start, end)` offsets counted
/// in Unicode scalar values. Offsets, never markup: callers decide how to render them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHighlight {
    pub field: String,
    pub ranges: Vec<(usize, usize)>,
}

/// A column summarized over the matches. `min`, `max` and `sum` are NULL when no match has
/// a value; `sum` is also NULL for a column that is not numeric. Sums are exact or the
/// request fails; an average is `sum / count`, left to the caller's choice of rounding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldStats {
    pub field: String,
    /// Matches with a non-NULL value.
    pub count: u64,
    pub min: Value,
    pub max: Value,
    pub sum: Value,
}

#[derive(Debug, Clone)]
pub struct SearchResponseHit {
    pub hit: SearchHit,
    pub highlights: Vec<SearchHighlight>,
}

#[derive(Debug, Clone)]
pub struct SearchResponse {
    pub hits: Vec<SearchResponseHit>,
    /// Matches after filters, before paging.
    pub total: u64,
    pub facets: Vec<FacetResult>,
    pub stats: Vec<FieldStats>,
    pub provenance: Provenance,
}

/// An indexed term that completes a typed prefix, with the number of the caller's
/// authorized rows that hold it. Terms are in indexed form: lowercase, and folded or
/// stemmed where the index's analyzer does that.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchSuggestion {
    pub term: String,
    pub documents: u64,
}

const MAX_SUGGESTIONS: usize = 100;

/// Postings and maintained statistics describe every stored row of the tenant. They are
/// exact only for a caller who sees every row unmodified; a row condition, a masked JSON
/// path or a hidden key column needs the scan over the authorized subset instead.
pub(super) fn sees_whole_corpus(table: &Table, policy: &AccessPolicy) -> bool {
    policy.using.is_none()
        && policy.denied_paths.is_empty()
        && !table.primary_key.iter().any(|column| {
            table.hidden_fields.contains(column) || policy.denied_fields.contains(column)
        })
}

const MAX_PAGE: usize = 1_000;
const MAX_FACETS: usize = 16;
const MAX_FACET_SIZE: usize = 1_000;
const MAX_FACET_VALUES: usize = 10_000;
const MAX_RANGE_BOUNDS: usize = 101;

fn field_value<'a>(row: &'a LabeledRow, field: &str) -> &'a Value {
    row.fields.get(field).map_or(&Value::Null, Datum::value)
}

/// A value usable as a facet bucket or sort key, with a total order through its encoding.
fn bucket_key(value: &Value) -> Result<Vec<u8>> {
    encode_key(&vec![value.clone()])
        .map_err(|_| Error::Unsupported("facet or sort over this column type".into()))
}

impl SearchFilter {
    pub(super) fn field(&self) -> &str {
        match self {
            Self::Equals { field, .. } | Self::In { field, .. } | Self::Range { field, .. } => {
                field
            }
        }
    }

    /// NULL satisfies no filter, as in SQL comparisons.
    pub(super) fn accepts(&self, row: &LabeledRow) -> Result<bool> {
        let actual = field_value(row, self.field());
        if actual == &Value::Null {
            return Ok(false);
        }
        let equals = |expected: &Value| -> Result<bool> {
            Ok(expected != &Value::Null && actual.compare(expected)? == std::cmp::Ordering::Equal)
        };
        Ok(match self {
            Self::Equals { value, .. } => equals(value)?,
            Self::In { values, .. } => {
                let mut found = false;
                for value in values {
                    found |= equals(value)?;
                }
                found
            }
            Self::Range { lower, upper, .. } => {
                let mut inside = true;
                if let Some((bound, inclusive)) = lower {
                    let order = actual.compare(bound)?;
                    inside &= order.is_gt() || (*inclusive && order.is_eq());
                }
                if let Some((bound, inclusive)) = upper {
                    let order = actual.compare(bound)?;
                    inside &= order.is_lt() || (*inclusive && order.is_eq());
                }
                inside
            }
        })
    }
}

impl Transaction {
    /// Text search with filters, facet counts, ordering and paging.
    ///
    /// Every count describes the caller's authorized matches: rows a policy hides are in
    /// neither the total nor any bucket, and a field the caller may not read cannot be
    /// filtered, counted, sorted or highlighted. Counts are exact or the request fails.
    pub fn search_request(&mut self, request: &SearchRequest) -> Result<SearchResponse> {
        let provenance = self.table(&request.table)?.storage.provenance();
        let result = self.search_request_inner(request);
        if result.is_err() {
            self.observe_control(provenance);
        }
        result
    }

    fn search_request_inner(&mut self, request: &SearchRequest) -> Result<SearchResponse> {
        if request.limit > MAX_PAGE
            || request.facets.len() > MAX_FACETS
            || request.stats.len() > MAX_FACETS
            || request.filters.len() > 64
            || request.highlight.len() > 16
            || (request.after.is_some() && request.offset != 0)
        {
            return Err(Error::ResourceLimit(
                "search page, facets, filters or highlight fields".into(),
            ));
        }
        // Read authority first: a caller without it learns nothing about indexes or columns.
        let table = self.readable_table(&request.table)?;
        let index = table
            .search
            .iter()
            .find(|index| index.name == request.index)
            .cloned()
            .ok_or(Error::NotFound)?;
        let known = |field: &str| table.columns.iter().any(|column| column.name == field);
        let mut used: Vec<&str> = request.filters.iter().map(SearchFilter::field).collect();
        for facet in &request.facets {
            match facet {
                SearchFacet::Terms { field, size } => {
                    if *size == 0 || *size > MAX_FACET_SIZE {
                        return Err(Error::ResourceLimit("facet size 1..1000".into()));
                    }
                    used.push(field);
                }
                SearchFacet::Ranges { field, bounds } => {
                    if bounds.len() < 2 || bounds.len() > MAX_RANGE_BOUNDS {
                        return Err(Error::ResourceLimit("facet range bounds 2..101".into()));
                    }
                    for pair in bounds.windows(2) {
                        if pair[0] == Value::Null
                            || pair[1] == Value::Null
                            || !pair[0].compare(&pair[1])?.is_lt()
                        {
                            return Err(Error::Validation("facet range bounds must ascend".into()));
                        }
                    }
                    used.push(field);
                }
                SearchFacet::Histogram { field, interval } => {
                    if *interval <= 0 {
                        return Err(Error::Validation(
                            "histogram interval must be positive".into(),
                        ));
                    }
                    if !table.columns.iter().any(|column| {
                        column.name == *field
                            && matches!(column.data_type, DataType::Int | DataType::Timestamp)
                    }) {
                        return Err(Error::Unsupported(
                            "histogram needs an integer or timestamp column".into(),
                        ));
                    }
                    used.push(field);
                }
            }
        }
        used.extend(request.stats.iter().map(String::as_str));
        if let SearchSort::Field { field, .. } = &request.sort {
            used.push(field);
        }
        for field in &request.highlight {
            if !index.fields.contains_key(field) {
                return Err(Error::Validation(
                    "highlight needs a field of this search index".into(),
                ));
            }
            used.push(field);
        }
        for field in used {
            if !known(field) {
                return Err(Error::Validation("unknown search request field".into()));
            }
            self.check_field(&request.table, field)?;
        }

        // Filters an ordered index answers narrow the candidates before any record is
        // read; every filter is still checked on the matches below.
        // ponytail: other filters run over the scored matches, and composite indexes are
        // not used. Extend when such a filter shows up as the selective one.
        let (results, _) = self.search_inner(
            &request.table,
            &request.index,
            &request.query,
            usize::MAX,
            false,
            &request.filters,
        )?;
        let mut provenance = results.provenance;
        let mut hits = Vec::new();
        for hit in results.hits {
            self.charge(1)?;
            let mut keep = true;
            for filter in &request.filters {
                keep &= filter.accepts(&hit.row)?;
            }
            if keep {
                hits.push(hit);
            }
        }
        let total = hits.len() as u64;

        let mut facets = Vec::with_capacity(request.facets.len());
        for facet in &request.facets {
            facets.push(match facet {
                SearchFacet::Terms { field, size } => {
                    let mut counts: BTreeMap<Vec<u8>, (Value, u64)> = BTreeMap::new();
                    let mut count = |value: &Value| -> Result<()> {
                        if value != &Value::Null {
                            counts
                                .entry(bucket_key(value)?)
                                .or_insert_with(|| (value.clone(), 0))
                                .1 += 1;
                            if counts.len() > MAX_FACET_VALUES {
                                return Err(Error::ResourceLimit("distinct facet values".into()));
                            }
                        }
                        Ok(())
                    };
                    for hit in &hits {
                        self.charge(1)?;
                        match field_value(&hit.row, field) {
                            // A row counts once per distinct element it holds.
                            Value::Array(elements) => {
                                let mut seen = BTreeSet::new();
                                for element in elements {
                                    if element != &Value::Null && seen.insert(bucket_key(element)?)
                                    {
                                        count(element)?;
                                    }
                                }
                            }
                            value => count(value)?,
                        }
                    }
                    let mut buckets: Vec<_> = counts.into_iter().collect();
                    buckets.sort_by(|a, b| b.1.1.cmp(&a.1.1).then_with(|| a.0.cmp(&b.0)));
                    let other_values = buckets.len().saturating_sub(*size) as u64;
                    buckets.truncate(*size);
                    FacetResult {
                        field: field.clone(),
                        buckets: buckets
                            .into_iter()
                            .map(|(_, (value, count))| FacetBucket {
                                value,
                                upper: None,
                                count,
                            })
                            .collect(),
                        other_values,
                    }
                }
                SearchFacet::Ranges { field, bounds } => {
                    let mut counts = vec![0u64; bounds.len() - 1];
                    for hit in &hits {
                        self.charge(1)?;
                        let value = field_value(&hit.row, field);
                        if value == &Value::Null {
                            continue;
                        }
                        for (position, pair) in bounds.windows(2).enumerate() {
                            if !value.compare(&pair[0])?.is_lt() && value.compare(&pair[1])?.is_lt()
                            {
                                counts[position] += 1;
                                break;
                            }
                        }
                    }
                    FacetResult {
                        field: field.clone(),
                        buckets: bounds
                            .windows(2)
                            .zip(counts)
                            .map(|(pair, count)| FacetBucket {
                                value: pair[0].clone(),
                                upper: Some(pair[1].clone()),
                                count,
                            })
                            .collect(),
                        other_values: 0,
                    }
                }
                SearchFacet::Histogram { field, interval } => {
                    let mut counts: BTreeMap<i64, u64> = BTreeMap::new();
                    let mut timestamps = false;
                    for hit in &hits {
                        self.charge(1)?;
                        let value = match field_value(&hit.row, field) {
                            Value::Int(value) => *value,
                            Value::Timestamp(value) => {
                                timestamps = true;
                                *value
                            }
                            _ => continue,
                        };
                        // Floor toward negative infinity, so buckets tile the whole range.
                        let start = value.div_euclid(*interval).saturating_mul(*interval);
                        *counts.entry(start).or_default() += 1;
                        if counts.len() > MAX_FACET_SIZE {
                            return Err(Error::ResourceLimit("histogram buckets".into()));
                        }
                    }
                    let wrap = |value: i64| {
                        if timestamps {
                            Value::Timestamp(value)
                        } else {
                            Value::Int(value)
                        }
                    };
                    FacetResult {
                        field: field.clone(),
                        buckets: counts
                            .into_iter()
                            .map(|(start, count)| FacetBucket {
                                value: wrap(start),
                                upper: start.checked_add(*interval).map(wrap),
                                count,
                            })
                            .collect(),
                        other_values: 0,
                    }
                }
            });
        }

        let mut stats = Vec::with_capacity(request.stats.len());
        for field in &request.stats {
            let numeric = table.columns.iter().any(|column| {
                column.name == *field
                    && matches!(
                        column.data_type,
                        DataType::Int | DataType::Decimal { .. } | DataType::Float
                    )
            });
            let mut summary = FieldStats {
                field: field.clone(),
                count: 0,
                min: Value::Null,
                max: Value::Null,
                sum: Value::Null,
            };
            for hit in &hits {
                self.charge(1)?;
                let value = field_value(&hit.row, field);
                if value == &Value::Null {
                    continue;
                }
                // Only values with a total order can be summarized.
                bucket_key(value)?;
                summary.count += 1;
                if summary.min == Value::Null || value.compare(&summary.min)?.is_lt() {
                    summary.min = value.clone();
                }
                if summary.max == Value::Null || value.compare(&summary.max)?.is_gt() {
                    summary.max = value.clone();
                }
                if numeric {
                    summary.sum = if summary.sum == Value::Null {
                        value.clone()
                    } else {
                        crate::expression::binary(BinaryOp::Add, &summary.sum, value)?
                    };
                }
            }
            stats.push(summary);
        }

        if let SearchSort::Field { field, descending } = &request.sort {
            let mut keyed = Vec::with_capacity(hits.len());
            for hit in hits {
                self.charge(1)?;
                let value = field_value(&hit.row, field);
                let sort = if value == &Value::Null {
                    None
                } else {
                    Some(bucket_key(value)?)
                };
                let key = encode_key(&hit.key)?;
                keyed.push((sort, key, hit));
            }
            keyed.sort_by(|a, b| {
                let values = match (&a.0, &b.0) {
                    (Some(a), Some(b)) if *descending => b.cmp(a),
                    (Some(a), Some(b)) => a.cmp(b),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                };
                values.then_with(|| a.1.cmp(&b.1))
            });
            hits = keyed.into_iter().map(|(_, _, hit)| hit).collect();
        }

        let skip = match &request.after {
            Some(after) => {
                hits.iter()
                    .position(|hit| &hit.key == after)
                    .ok_or_else(|| {
                        Error::Validation("search continuation key not in results".into())
                    })?
                    + 1
            }
            None => request.offset,
        };
        let terms = if request.highlight.is_empty() {
            Vec::new()
        } else {
            SearchQuery::parse(&index, &request.query)?
                .analyze(&index)
                .map(|query| query.terms())
                .unwrap_or_default()
        };
        let mut page = Vec::new();
        for hit in hits.into_iter().skip(skip).take(request.limit) {
            self.charge(1)?;
            provenance = provenance.union(hit.row.provenance());
            let highlights = self.search_highlights(&index, &terms, &hit, &request.highlight)?;
            page.push(SearchResponseHit { hit, highlights });
        }
        Ok(SearchResponse {
            hits: page,
            total,
            facets,
            stats,
            provenance,
        })
    }

    /// The most frequent indexed terms that start with `prefix`, for completing a word as
    /// it is typed. `field` limits the answer to one field of the index.
    ///
    /// Counts are rows the caller may read: a term held only by rows a policy hides is
    /// not suggested. The prefix is one word, matched in the index's case and accent
    /// form and never stemmed. Ordered by rows descending, then term.
    pub fn search_suggest(
        &mut self,
        table: &str,
        index: &str,
        field: Option<&str>,
        prefix: &str,
        limit: usize,
    ) -> Result<Vec<SearchSuggestion>> {
        let provenance = self.table(table)?.storage.provenance();
        let result = self.search_suggest_inner(table, index, field, prefix, limit, false);
        if result.is_err() {
            self.observe_control(provenance);
        }
        result
    }

    pub(super) fn search_suggest_inner(
        &mut self,
        table: &str,
        index: &str,
        field: Option<&str>,
        prefix: &str,
        limit: usize,
        force_reference: bool,
    ) -> Result<Vec<SearchSuggestion>> {
        if limit == 0 || limit > MAX_SUGGESTIONS {
            return Err(Error::ResourceLimit("suggestions 1..100".into()));
        }
        // Read authority first: a caller without it learns nothing about indexes or fields.
        let t = self.readable_table(table)?;
        let i = t
            .search
            .iter()
            .find(|i| i.name == index)
            .cloned()
            .ok_or(Error::NotFound)?;
        for f in i.fields.keys() {
            self.check_field(table, f)?;
        }
        if field.is_some_and(|field| !i.fields.contains_key(field)) {
            return Err(Error::Validation(
                "suggest needs a field of this search index".into(),
            ));
        }
        let policy = self.policy(table, false)?;
        let prefix = Analyzer::named(&i.analyzer)?.pattern(prefix.trim());
        if prefix.is_empty() || prefix.len() > 256 || prefix.contains(char::is_whitespace) {
            return Err(Error::Validation(
                "suggest prefix must be one word of at most 256 bytes".into(),
            ));
        }
        let fields: Vec<&String> = i
            .fields
            .keys()
            .filter(|f| field.is_none_or(|field| field == *f))
            .collect();
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        let mut count = |term: &str, rows: u64| -> Result<()> {
            *counts.entry(term.to_owned()).or_default() += rows;
            if counts.len() > MAX_FACET_VALUES {
                return Err(Error::ResourceLimit("distinct suggested terms".into()));
            }
            Ok(())
        };
        if sees_whole_corpus(&t, &policy) && !force_reference {
            self.charge(1)?;
            self.read_tables.insert(t.name.clone());
            // A row holding the term in several fields counts once: union the postings.
            let mut holders: BTreeMap<String, imbl::OrdSet<String>> = BTreeMap::new();
            for f in &fields {
                let base = format!(
                    "{}{}:{f}:",
                    access_prefix(&t, &self.session.tenant, "text"),
                    i.name
                );
                let start = format!("{base}{prefix}");
                let mut entries = 0u64;
                for (entry, references) in self.working.access.range(start.clone()..) {
                    if !entry.starts_with(&start) {
                        break;
                    }
                    entries += 1;
                    let term = &entry[base.len()..];
                    if i.stop_words.contains(term) {
                        continue;
                    }
                    if fields.len() == 1 {
                        count(term, references.len() as u64)?;
                    } else {
                        let held = holders.entry(term.to_owned()).or_default();
                        *held = std::mem::take(held).union(references.clone());
                        if holders.len() > MAX_FACET_VALUES {
                            return Err(Error::ResourceLimit("distinct suggested terms".into()));
                        }
                    }
                }
                self.charge(entries)?;
            }
            for (term, held) in holders {
                count(&term, held.len() as u64)?;
            }
        } else {
            // The authorized subset: terms come only from rows the caller may read.
            for row in self.scan(table)?.rows {
                self.charge(1)?;
                let key = record_key(&t, &self.session.tenant, &t.key(&row.values())?)?;
                let stored = self
                    .working
                    .records
                    .get(&key)
                    .ok_or(Error::Corruption)?
                    .clone();
                let mut held = BTreeSet::new();
                for f in &fields {
                    if let Some(terms) = stored.derived.terms.get(&format!("{}:{f}", i.name)) {
                        self.charge(terms.len() as u64)?;
                        held.extend(terms.keys().filter(|term| {
                            term.starts_with(&prefix) && !i.stop_words.contains(*term)
                        }));
                    }
                }
                for term in held {
                    count(term, 1)?;
                }
            }
        }
        let mut suggestions: Vec<_> = counts
            .into_iter()
            .filter(|(_, documents)| *documents > 0)
            .map(|(term, documents)| SearchSuggestion { term, documents })
            .collect();
        suggestions.sort_by(|a, b| {
            b.documents
                .cmp(&a.documents)
                .then_with(|| a.term.cmp(&b.term))
        });
        suggestions.truncate(limit);
        Ok(suggestions)
    }

    /// Locates the query's words in the stored text of the requested fields.
    ///
    /// Each stored word is analyzed exactly as it was indexed and compared with the query's
    /// positive terms for that field, so stemmed, folded, prefix, wildcard and fuzzy matches
    /// are all located. Words of a phrase are located individually.
    fn search_highlights(
        &mut self,
        index: &SearchIndex,
        terms: &[SearchTerm],
        hit: &SearchHit,
        fields: &[String],
    ) -> Result<Vec<SearchHighlight>> {
        let mut highlights = Vec::with_capacity(fields.len());
        if fields.is_empty() {
            return Ok(highlights);
        }
        let analyzer = Analyzer::named(&index.analyzer)?;
        for field in fields {
            let mut ranges = Vec::new();
            if let Value::Text(text) = field_value(&hit.row, field) {
                let scoped: Vec<&SearchTerm> = terms
                    .iter()
                    .filter(|term| term.field.as_ref().is_none_or(|scope| scope == field))
                    .collect();
                let (mut byte, mut scalar) = (0, 0);
                for (offset, word) in text.unicode_word_indices() {
                    self.charge(1)?;
                    scalar += text[byte..offset].chars().count();
                    byte = offset;
                    let token = analyzer.word(word);
                    if !index.stop_words.contains(&token)
                        && scoped.iter().any(|term| term.matches(&token))
                    {
                        ranges.push((scalar, scalar + word.chars().count()));
                    }
                }
            }
            highlights.push(SearchHighlight {
                field: field.clone(),
                ranges,
            });
        }
        Ok(highlights)
    }
}

// ---- Text analysis -----------------------------------------------------------------

use rust_stemmers::{Algorithm, Stemmer};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// Analyzer names are versioned and never change meaning: postings are stored as analyzed,
/// so a different analysis is a different name and a replaced index.
const STEMMED: [(&str, Algorithm); 18] = [
    ("arabic_v1", Algorithm::Arabic),
    ("danish_v1", Algorithm::Danish),
    ("dutch_v1", Algorithm::Dutch),
    ("english_v1", Algorithm::English),
    ("finnish_v1", Algorithm::Finnish),
    ("french_v1", Algorithm::French),
    ("german_v1", Algorithm::German),
    ("greek_v1", Algorithm::Greek),
    ("hungarian_v1", Algorithm::Hungarian),
    ("italian_v1", Algorithm::Italian),
    ("norwegian_v1", Algorithm::Norwegian),
    ("portuguese_v1", Algorithm::Portuguese),
    ("romanian_v1", Algorithm::Romanian),
    ("russian_v1", Algorithm::Russian),
    ("spanish_v1", Algorithm::Spanish),
    ("swedish_v1", Algorithm::Swedish),
    ("tamil_v1", Algorithm::Tamil),
    ("turkish_v1", Algorithm::Turkish),
];

/// Every analyzer an index may name: `unicode_v1` (word split and lowercase), `folded_v1`
/// (also strips accents), and one stemming analyzer per Snowball language.
pub fn search_analyzers() -> Vec<&'static str> {
    ["unicode_v1", "folded_v1"]
        .into_iter()
        .chain(STEMMED.iter().map(|(name, _)| *name))
        .collect()
}

/// Lowercased, with compatibility decomposition and combining marks removed.
fn fold(word: &str) -> String {
    word.nfkd().filter(|c| !is_combining_mark(*c)).collect()
}

struct Analyzer {
    fold: bool,
    stemmer: Option<Stemmer>,
}

impl Analyzer {
    fn named(name: &str) -> Result<Self> {
        match name {
            "unicode_v1" => Ok(Self {
                fold: false,
                stemmer: None,
            }),
            "folded_v1" => Ok(Self {
                fold: true,
                stemmer: None,
            }),
            _ => STEMMED
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, algorithm)| Self {
                    fold: true,
                    stemmer: Some(Stemmer::create(*algorithm)),
                })
                .ok_or_else(|| Error::Validation("unknown search analyzer".into())),
        }
    }

    /// One word as it is indexed. Stemming sees the accented word; folding follows.
    fn word(&self, word: &str) -> String {
        let lower = word.to_lowercase();
        let stemmed = match &self.stemmer {
            Some(stemmer) => stemmer.stem(&lower).into_owned(),
            None => lower,
        };
        if self.fold { fold(&stemmed) } else { stemmed }
    }

    /// A pattern word: case and accents like the index, but never stemmed, because a
    /// prefix or wildcard describes the shape of an indexed term, not a word.
    fn pattern(&self, text: &str) -> String {
        let lower = text.to_lowercase();
        if self.fold { fold(&lower) } else { lower }
    }
}

pub(super) fn analyze(analyzer: &str, text: &str) -> Result<Vec<String>> {
    let analyzer = Analyzer::named(analyzer)?;
    Ok(text
        .unicode_words()
        .map(|word| analyzer.word(word))
        .collect())
}

/// Validates the analyzer and stores stop words and synonyms in analyzed form.
pub(super) fn normalize_index(index: &mut SearchIndex) -> Result<()> {
    Analyzer::named(&index.analyzer)?;
    let one = |word: &str| -> Result<String> {
        let mut words = analyze(&index.analyzer, word)?;
        if words.len() != 1 {
            return Err(Error::Validation(
                "stop word or synonym must analyze to one word".into(),
            ));
        }
        Ok(words.remove(0))
    };
    let mut stops = BTreeSet::new();
    for word in &index.stop_words {
        stops.insert(one(word)?);
    }
    if index.synonyms.len() > 1_000 {
        return Err(Error::ResourceLimit("search synonyms".into()));
    }
    let mut synonyms: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (word, alternatives) in &index.synonyms {
        if alternatives.is_empty() || alternatives.len() > 16 {
            return Err(Error::ResourceLimit("synonym alternatives 1..16".into()));
        }
        let entry = synonyms.entry(one(word)?).or_default();
        for alternative in alternatives {
            entry.insert(one(alternative)?);
        }
    }
    index.stop_words = stops;
    index.synonyms = synonyms;
    Ok(())
}

/// `*` matches any run of characters, `?` exactly one.
pub(super) fn wildcard_matches(pattern: &str, word: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let word: Vec<char> = word.chars().collect();
    let (mut p, mut w) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while w < word.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == word[w]) {
            p += 1;
            w += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, w));
            p += 1;
        } else if let Some((star_p, star_w)) = star {
            p = star_p + 1;
            w = star_w + 1;
            star = Some((star_p, star_w + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// Whether `word` is within `distance` insertions, deletions or substitutions of `target`.
pub(super) fn within_edits(target: &str, word: &str, distance: u8) -> bool {
    let distance = usize::from(distance);
    let target: Vec<char> = target.chars().collect();
    let word: Vec<char> = word.chars().collect();
    if target.len().abs_diff(word.len()) > distance {
        return false;
    }
    let mut previous: Vec<usize> = (0..=word.len()).collect();
    for (i, a) in target.iter().enumerate() {
        let mut current = vec![i + 1];
        for (j, b) in word.iter().enumerate() {
            current.push(
                (previous[j] + usize::from(a != b))
                    .min(previous[j + 1] + 1)
                    .min(current[j] + 1),
            );
        }
        if current.iter().min().is_some_and(|best| *best > distance) {
            return false;
        }
        previous = current;
    }
    previous[word.len()] <= distance
}

// ---- Query language ----------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum Lexeme {
    Open,
    Close,
    And,
    Or,
    Not,
    /// A quoted phrase with its optional `field:` prefix.
    Phrase(Option<String>, String),
    Word(String),
}

fn lex(query: &str) -> Result<Vec<Lexeme>> {
    let mut lexemes = Vec::new();
    let mut rest = query.trim_start();
    while !rest.is_empty() {
        let first = rest.chars().next().unwrap_or(' ');
        if first == '(' || first == ')' {
            lexemes.push(if first == '(' {
                Lexeme::Open
            } else {
                Lexeme::Close
            });
            rest = rest[1..].trim_start();
            continue;
        }
        // A chunk runs to whitespace or a parenthesis; a quote inside it runs to its pair.
        let quote = rest.find('"');
        let boundary = rest
            .find(|c: char| c.is_whitespace() || c == '(' || c == ')')
            .unwrap_or(rest.len());
        if let Some(open) = quote.filter(|open| *open < boundary) {
            let close = rest[open + 1..]
                .find('"')
                .ok_or_else(|| Error::Validation("unmatched search quote".into()))?
                + open
                + 1;
            let field = match rest[..open].strip_suffix(':') {
                Some(field) if valid_name(field) => Some(field.to_owned()),
                None if open == 0 => None,
                _ => return Err(Error::Validation("search phrase prefix".into())),
            };
            let after = &rest[close + 1..];
            if !after.is_empty() && !after.starts_with(|c: char| c.is_whitespace() || c == ')') {
                return Err(Error::Validation("text after a search phrase".into()));
            }
            lexemes.push(Lexeme::Phrase(field, rest[open + 1..close].to_owned()));
            rest = after.trim_start();
            continue;
        }
        let chunk = &rest[..boundary];
        lexemes.push(match chunk {
            "AND" => Lexeme::And,
            "OR" => Lexeme::Or,
            "NOT" => Lexeme::Not,
            _ => Lexeme::Word(chunk.to_owned()),
        });
        rest = rest[boundary..].trim_start();
    }
    Ok(lexemes)
}

struct QueryParser<'a> {
    index: &'a SearchIndex,
    analyzer: Analyzer,
    lexemes: Vec<Lexeme>,
    position: usize,
    depth: usize,
}

impl QueryParser<'_> {
    fn peek(&self) -> Option<&Lexeme> {
        self.lexemes.get(self.position)
    }

    // or := and ("OR" and)*
    fn or(&mut self) -> Result<SearchQuery> {
        let mut left = self.and()?;
        while self.peek() == Some(&Lexeme::Or) {
            self.position += 1;
            left = SearchQuery::Or(Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }

    // and := not (["AND"] not)*, so adjacent terms are a conjunction
    fn and(&mut self) -> Result<SearchQuery> {
        let mut left = self.not()?;
        loop {
            match self.peek() {
                Some(Lexeme::And) => self.position += 1,
                Some(Lexeme::Or | Lexeme::Close) | None => return Ok(left),
                _ => {}
            }
            left = SearchQuery::And(Box::new(left), Box::new(self.not()?));
        }
    }

    // not := "NOT" not | primary
    fn not(&mut self) -> Result<SearchQuery> {
        if self.peek() != Some(&Lexeme::Not) {
            return self.primary();
        }
        self.position += 1;
        self.nested(|parser| Ok(SearchQuery::Not(Box::new(parser.not()?))))
    }

    fn nested(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<SearchQuery>,
    ) -> Result<SearchQuery> {
        if self.depth >= 32 {
            return Err(Error::ResourceLimit("search query nesting".into()));
        }
        self.depth += 1;
        let parsed = parse(self);
        self.depth -= 1;
        parsed
    }

    fn primary(&mut self) -> Result<SearchQuery> {
        let lexeme = self
            .lexemes
            .get(self.position)
            .ok_or_else(|| Error::Validation("incomplete search query".into()))?;
        self.position += 1;
        match lexeme {
            Lexeme::Open => {
                let inner = self.nested(Self::or)?;
                if self.peek() != Some(&Lexeme::Close) {
                    return Err(Error::Validation("unclosed search parenthesis".into()));
                }
                self.position += 1;
                Ok(inner)
            }
            Lexeme::Phrase(field, text) => Ok(SearchQuery::Phrase {
                field: field.clone(),
                words: text
                    .unicode_words()
                    .map(|word| self.analyzer.word(word))
                    .collect(),
            }),
            Lexeme::Word(chunk) => {
                let chunk = chunk.clone();
                self.word(&chunk)
            }
            _ => Err(Error::Validation("misplaced search operator".into())),
        }
    }

    /// `[field:]text[*][~[N]][^boost]`, where `text` may hold `*` and `?`.
    fn word(&self, chunk: &str) -> Result<SearchQuery> {
        let (chunk, boost) = match chunk.rsplit_once('^') {
            Some((head, boost)) => {
                let boost: f64 = boost
                    .parse()
                    .map_err(|_| Error::Validation("search boost".into()))?;
                if !boost.is_finite() || boost <= 0.0 || boost > 1_000.0 {
                    return Err(Error::Validation("search boost".into()));
                }
                (head, boost)
            }
            None => (chunk, 1.0),
        };
        let (chunk, fuzzy) = match chunk.rsplit_once('~') {
            Some((head, "")) => (head, Some(None)),
            Some((head, edits)) => match edits {
                "0" | "1" | "2" => (head, Some(edits.parse::<u8>().ok())),
                _ => return Err(Error::Validation("search edit distance 0..2".into())),
            },
            None => (chunk, None),
        };
        let (field, body) = match chunk.split_once(':') {
            Some((field, body)) if valid_name(field) => (Some(field.to_owned()), body),
            _ => (None, chunk),
        };
        let one = |words: Vec<String>| -> Result<String> {
            <[String; 1]>::try_from(words)
                .map(|[word]| word)
                .map_err(|_| Error::Validation("search term must tokenize to one word".into()))
        };
        let analyzed = |text: &str| -> Result<String> {
            one(text
                .unicode_words()
                .map(|word| self.analyzer.word(word))
                .collect())
        };
        let (word, kind) = if body.contains(['*', '?']) {
            if fuzzy.is_some() {
                return Err(Error::Validation("fuzzy wildcard search term".into()));
            }
            let stem = body
                .strip_suffix('*')
                .filter(|stem| !stem.contains(['*', '?']));
            if let Some(stem) = stem {
                // One word followed by `*`: a prefix, exactly as before.
                (
                    one(stem
                        .unicode_words()
                        .map(|word| self.analyzer.pattern(word))
                        .collect())?,
                    TermKind::Prefix,
                )
            } else {
                let pattern = self.analyzer.pattern(body);
                if !pattern.chars().any(char::is_alphanumeric)
                    || pattern
                        .chars()
                        .any(|c| !(c.is_alphanumeric() || c == '*' || c == '?' || c == '_'))
                {
                    return Err(Error::Validation("search wildcard pattern".into()));
                }
                (pattern, TermKind::Wildcard)
            }
        } else {
            let word = analyzed(body)?;
            let kind = match fuzzy {
                None => TermKind::Exact,
                Some(Some(edits)) => TermKind::Fuzzy(edits),
                // Unspecified distance grows with the word, as Lucene's AUTO does.
                Some(None) => TermKind::Fuzzy(match word.chars().count() {
                    0..=2 => 0,
                    3..=5 => 1,
                    _ => 2,
                }),
            };
            (word, kind)
        };
        let term = |word: String| {
            SearchQuery::Term(SearchTerm {
                field: field.clone(),
                word,
                kind,
                boost,
            })
        };
        let mut query = term(word.clone());
        // Synonyms widen an exact word to its alternatives; each is scored as its own term.
        if kind == TermKind::Exact
            && let Some(alternatives) = self.index.synonyms.get(&word)
        {
            for alternative in alternatives {
                query = SearchQuery::Or(Box::new(query), Box::new(term(alternative.clone())));
            }
        }
        Ok(query)
    }
}

impl SearchQuery {
    /// Parses the query language for one index:
    /// `OR` binds loosest, then `AND` (also implied between adjacent terms), then `NOT`;
    /// parentheses group. Terms are `word`, `field:word`, `"a phrase"`, `prefix*`,
    /// `wild?card*`, `word~` or `word~N` (edit distance) and any term with `^boost`.
    pub(super) fn parse(index: &SearchIndex, query: &str) -> Result<Self> {
        let query = query.trim();
        if query.is_empty() || query.len() > 4096 || query.split_whitespace().count() > 128 {
            return Err(Error::Validation("search query length".into()));
        }
        let mut parser = QueryParser {
            index,
            analyzer: Analyzer::named(&index.analyzer)?,
            lexemes: lex(query)?,
            position: 0,
            depth: 0,
        };
        let parsed = parser.or()?;
        if parser.position != parser.lexemes.len() {
            return Err(Error::Validation("unbalanced search parenthesis".into()));
        }
        Ok(parsed)
    }
}
