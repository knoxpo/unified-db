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
    /// A facet stored in the index's settings, with its stored kind, size and order.
    /// Without a field, every stored facet the caller may read.
    Configured {
        #[serde(default)]
        field: Option<String>,
    },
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
    /// Order of the hits; without it the index's stored default applies, else the score.
    #[serde(default)]
    pub sort: Option<SearchSort>,
    #[serde(default)]
    pub offset: usize,
    /// Page size; without it the index's stored default applies.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Continue after the hit with this primary key instead of counting an offset.
    #[serde(default)]
    pub after: Option<Key>,
    /// Indexed text fields whose matching words should be located in each returned hit.
    /// Without it the index's stored default applies; an empty list asks for none.
    #[serde(default)]
    pub highlight: Option<Vec<String>>,
    /// Indexed text field to excerpt length in words, overriding the stored snippets.
    #[serde(default)]
    pub snippets: Option<BTreeMap<String, u16>>,
    /// Whether to keep one hit per value of the index's stored distinct column.
    #[serde(default)]
    pub distinct: Option<bool>,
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

/// The run of consecutive words of one field that holds the most query words, as scalar
/// offsets `start..end`, with the matching words inside it. Earliest run on a tie.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchSnippet {
    pub field: String,
    pub start: usize,
    pub end: usize,
    pub ranges: Vec<(usize, usize)>,
}

#[derive(Debug, Clone)]
pub struct SearchResponseHit {
    pub hit: SearchHit,
    pub highlights: Vec<SearchHighlight>,
    pub snippets: Vec<SearchSnippet>,
}

#[derive(Debug, Clone)]
pub struct SearchResponse {
    pub hits: Vec<SearchResponseHit>,
    /// Matches after filters, before paging; with distinct, the hits kept.
    pub total: u64,
    /// Facets and stats count every matching row, also the ones distinct folds away.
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
const MAX_SNIPPETS: usize = 16;
const MAX_SNIPPET_WORDS: u16 = 200;

fn field_value<'a>(row: &'a LabeledRow, field: &str) -> &'a Value {
    row.fields.get(field).map_or(&Value::Null, Datum::value)
}

/// Counts per distinct value: a list while there are few, a hash table after.
enum Tally<K> {
    Few(Vec<(K, u64)>),
    Many(FastMap<K, u64>),
}
impl<K> Default for Tally<K> {
    fn default() -> Self {
        Self::Few(Vec::new())
    }
}
impl<K: Eq + std::hash::Hash + Copy> Tally<K> {
    fn add(&mut self, key: K) {
        match self {
            Self::Few(list) => {
                if let Some(entry) = list.iter_mut().find(|entry| entry.0 == key) {
                    entry.1 += 1;
                } else if list.len() < 8 {
                    list.push((key, 1));
                } else {
                    let mut map: FastMap<K, u64> = list.drain(..).collect();
                    map.insert(key, 1);
                    *self = Self::Many(map);
                }
            }
            Self::Many(map) => *map.entry(key).or_default() += 1,
        }
    }
    fn len(&self) -> usize {
        match self {
            Self::Few(list) => list.len(),
            Self::Many(map) => map.len(),
        }
    }
    fn drain(self) -> Vec<(K, u64)> {
        match self {
            Self::Few(list) => list,
            Self::Many(map) => map.into_iter().collect(),
        }
    }
}

/// A column of a match: from its stored record when its row was not built, else its row.
fn hit_value<'a>(hit: &'a SearchHit, field: &str) -> &'a Value {
    match &hit.stored {
        Some(stored) => stored.row.get(field).unwrap_or(&Value::Null),
        None => field_value(&hit.row, field),
    }
}

/// A column of a stored record.
fn stored_value<'a>(record: &'a StoredRow, field: &str) -> &'a Value {
    record.row.get(field).unwrap_or(&Value::Null)
}

/// Term facet buckets by encoded value: the value and its matches.
type Buckets = BTreeMap<Vec<u8>, (Value, u64)>;

/// Adds `rows` matches to `value`'s bucket; Null has none.
fn add_bucket(counts: &mut Buckets, value: &Value, rows: u64) -> Result<()> {
    if value != &Value::Null {
        counts
            .entry(bucket_key(value)?)
            .or_insert_with(|| (value.clone(), 0))
            .1 += rows;
        if counts.len() > MAX_FACET_VALUES {
            return Err(Error::ResourceLimit("distinct facet values".into()));
        }
    }
    Ok(())
}

/// Counts one match's value: a row counts once per distinct element of an array it holds.
fn tally_row(counts: &mut Buckets, value: &Value) -> Result<()> {
    let Value::Array(elements) = value else {
        return add_bucket(counts, value, 1);
    };
    let mut seen = BTreeSet::new();
    for element in elements {
        if element != &Value::Null && seen.insert(bucket_key(element)?) {
            add_bucket(counts, element, 1)?;
        }
    }
    Ok(())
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
    #[cfg(test)]
    pub(super) fn accepts(&self, row: &LabeledRow) -> Result<bool> {
        self.accepts_value(field_value(row, self.field()))
    }
    pub(super) fn accepts_value(&self, actual: &Value) -> Result<bool> {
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
        // Read authority first: a caller without it learns nothing about indexes or columns.
        let table = self.readable_table(&request.table)?;
        let index = table
            .search
            .iter()
            .find(|index| index.name == request.index)
            .cloned()
            .ok_or(Error::NotFound)?;
        let known = |field: &str| table.columns.iter().any(|column| column.name == field);
        let unknown = || Error::Validation("unknown search request field".into());
        // Explicit request fields win; the index's stored settings fill what is left out.
        let settings = &index.settings;
        let limit = request
            .limit
            .or(settings.default_limit)
            .ok_or_else(|| Error::Validation("search limit".into()))?;
        let highlight = request
            .highlight
            .clone()
            .unwrap_or_else(|| settings.default_highlight.clone());
        let snippets = request
            .snippets
            .clone()
            .unwrap_or_else(|| settings.snippets.clone());
        let distinct =
            match request.distinct {
                Some(false) => None,
                Some(true) => Some(settings.distinct.clone().ok_or_else(|| {
                    Error::Validation("search index has no distinct column".into())
                })?),
                None => settings.distinct.clone(),
            };
        let sort = request
            .sort
            .clone()
            .or_else(|| {
                settings
                    .default_sort
                    .as_ref()
                    .map(|rank| SearchSort::Field {
                        field: rank.field.clone(),
                        descending: rank.descending,
                    })
            })
            .unwrap_or_default();
        let ranked = sort == SearchSort::Score
            && (!settings.ranking.is_empty() || !settings.custom_ranking.is_empty());
        let mut facets: Vec<(SearchFacet, FacetOrder)> = Vec::new();
        for facet in &request.facets {
            let SearchFacet::Configured { field } = facet else {
                facets.push((facet.clone(), FacetOrder::Count));
                continue;
            };
            // A named field is checked before it is looked up, so the answer never says
            // whether a column the caller may not read is configured.
            if let Some(field) = field {
                if !known(field) {
                    return Err(unknown());
                }
                self.check_field(&request.table, field)?;
                if !settings.facets.iter().any(|stored| &stored.field == field) {
                    return Err(Error::Validation("facet is not configured".into()));
                }
            }
            for stored in &settings.facets {
                let wanted = field.as_ref().is_none_or(|field| field == &stored.field);
                // Asking for all configured facets leaves out the unreadable ones.
                if !wanted || self.check_field(&request.table, &stored.field).is_err() {
                    continue;
                }
                let field = stored.field.clone();
                facets.push((
                    match stored.kind {
                        FacetKind::Terms => SearchFacet::Terms {
                            field,
                            size: stored.size,
                        },
                        FacetKind::Histogram { interval } => {
                            SearchFacet::Histogram { field, interval }
                        }
                    },
                    stored.order,
                ));
            }
        }
        if limit > MAX_PAGE
            || facets.len() > MAX_FACETS
            || request.stats.len() > MAX_FACETS
            || request.filters.len() > 64
            || highlight.len() > 16
            || snippets.len() > MAX_SNIPPETS
            || (request.after.is_some() && request.offset != 0)
        {
            return Err(Error::ResourceLimit(
                "search page, facets, filters, highlight or snippet fields".into(),
            ));
        }
        if snippets
            .values()
            .any(|words| !(1..=MAX_SNIPPET_WORDS).contains(words))
        {
            return Err(Error::ResourceLimit("snippet words 1..200".into()));
        }
        let mut used: Vec<&str> = request.filters.iter().map(SearchFilter::field).collect();
        for (facet, _) in &facets {
            match facet {
                SearchFacet::Configured { .. } => return Err(Error::Corruption),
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
        if let SearchSort::Field { field, .. } = &sort {
            used.push(field);
        }
        for field in highlight.iter().chain(snippets.keys()) {
            if !index.fields.contains_key(field) {
                return Err(Error::Validation(
                    "highlight and snippets need a field of this search index".into(),
                ));
            }
            // A related field is authorized with the index itself, in `search_inner`.
            if related::related_field(field).is_none() {
                used.push(field);
            }
        }
        // Ordering or folding by a column the caller may not read is refused, never done
        // silently: the order of the hits would describe the hidden values.
        if ranked {
            used.extend(
                settings
                    .custom_ranking
                    .iter()
                    .map(|rank| rank.field.as_str()),
            );
        }
        used.extend(distinct.as_deref());
        for field in &used {
            if !known(field) {
                return Err(unknown());
            }
            self.check_field(&request.table, field)?;
        }
        // A page ordered by score alone needs no value of any other match: the best
        // `offset + limit` are enough and the rest are only counted.
        let page_only = request.filters.is_empty()
            && facets.is_empty()
            && request.stats.is_empty()
            && sort == SearchSort::Score
            && !ranked
            && distinct.is_none()
            && request.after.is_none();
        // Term facets on columns, and nothing else that needs every match, are counted from
        // facet codes while the matches merge; that path keeps only the page. Any other path
        // still returns every match, counted below.
        let count: Option<Vec<usize>> = if !facets.is_empty()
            && request.stats.is_empty()
            && sort == SearchSort::Score
            && !ranked
            && distinct.is_none()
            && request.after.is_none()
        {
            facets
                .iter()
                .map(|(facet, _)| match facet {
                    SearchFacet::Terms { field, .. } => {
                        table.columns.iter().position(|c| &c.name == field)
                    }
                    _ => None,
                })
                .collect()
        } else {
            None
        };

        // Filters an ordered index answers narrow the candidates before any record is
        // read; every filter is still checked on the matches below.
        // ponytail: other filters run over the scored matches, and composite indexes are
        // not used. Extend when such a filter shows up as the selective one.
        // Otherwise every match is kept, without building its row: the columns checked
        // above are read from the stored records and rows are built for the page only.
        // Only a cursor or a distinct column needs every match in score order; another sort
        // or the ranking rules order the hits again below; otherwise only the page does.
        let ordered = if request.after.is_some() || distinct.is_some() {
            usize::MAX
        } else if ranked || sort != SearchSort::Score {
            0
        } else {
            request.offset.saturating_add(limit)
        };
        let (results, from_postings) = self.search_inner_ordered(
            &request.table,
            &request.index,
            &request.query,
            if page_only {
                request.offset.saturating_add(limit)
            } else {
                usize::MAX
            },
            false,
            &request.filters,
            true,
            page_only,
            ordered,
            count
                .as_deref()
                .map(|columns| (columns, request.offset.saturating_add(limit))),
        )?;
        let _ = from_postings;
        let matched = results.matched;
        let mut counted = results.counted;
        let mut provenance = results.provenance;
        let mut hits = Vec::new();
        for hit in results.hits {
            self.charge(1)?;
            let mut keep = true;
            for filter in &request.filters {
                keep &= filter.accepts_value(hit_value(&hit, filter.field()))?;
            }
            if keep {
                hits.push(hit);
            }
        }
        let mut total = if page_only || counted.is_some() {
            matched as u64
        } else {
            hits.len() as u64
        };

        let resolved = facets;
        let mut facets = Vec::with_capacity(resolved.len());
        for (position, (facet, order)) in resolved.iter().enumerate() {
            facets.push(match facet {
                SearchFacet::Configured { .. } => return Err(Error::Corruption),
                SearchFacet::Terms { field, size } => {
                    let mut counts: Buckets = BTreeMap::new();
                    if let Some(mut tally) = counted
                        .as_mut()
                        .map(|tallies| std::mem::take(&mut tallies[position]))
                    {
                        // Counted while merging, by code: each distinct value is read from
                        // one record that holds it; matches without a code from their rows.
                        let coded = tally.drain();
                        for (rows, record) in &coded {
                            self.charge(1)?;
                            add_bucket(&mut counts, stored_value(record, field), *rows)?;
                        }
                        for record in &tally.uncoded {
                            self.charge(1)?;
                            tally_row(&mut counts, stored_value(record, field))?;
                        }
                    } else {
                        // Text and integer values, the usual facet columns, are tallied by
                        // borrowed value and encoded once per distinct value afterwards.
                        // A facet column usually holds a few distinct values: a short list
                        // searched in place beats hashing every value; it moves to a hash
                        // table past 64. The buckets are ordered once below.
                        let mut texts: Tally<&str> = Tally::default();
                        let mut integers: Tally<i64> = Tally::default();
                        for hit in &hits {
                            self.charge(1)?;
                            match hit_value(hit, field) {
                                Value::Text(text) => {
                                    texts.add(text.as_str());
                                    if texts.len() > MAX_FACET_VALUES {
                                        return Err(Error::ResourceLimit(
                                            "distinct facet values".into(),
                                        ));
                                    }
                                }
                                Value::Int(integer) => {
                                    integers.add(*integer);
                                    if integers.len() > MAX_FACET_VALUES {
                                        return Err(Error::ResourceLimit(
                                            "distinct facet values".into(),
                                        ));
                                    }
                                }
                                value => tally_row(&mut counts, value)?,
                            }
                        }
                        let tallied = texts
                            .drain()
                            .into_iter()
                            .map(|(text, rows)| (Value::Text(text.to_owned()), rows))
                            .chain(
                                integers
                                    .drain()
                                    .into_iter()
                                    .map(|(integer, rows)| (Value::Int(integer), rows)),
                            );
                        for (value, rows) in tallied {
                            add_bucket(&mut counts, &value, rows)?;
                        }
                    }
                    let mut buckets: Vec<_> = counts.into_iter().collect();
                    // The map is already in value order, which is the alphabetical one.

                    if *order == FacetOrder::Count {
                        buckets.sort_by(|a, b| b.1.1.cmp(&a.1.1).then_with(|| a.0.cmp(&b.0)));
                    }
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
                        let value = hit_value(hit, field);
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
                        let value = match hit_value(hit, field) {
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
                let value = hit_value(hit, field);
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

        if let SearchSort::Field { field, descending } = &sort {
            let mut keyed = Vec::with_capacity(hits.len());
            for hit in hits {
                self.charge(1)?;
                let value = hit_value(&hit, field);
                let sort = if value == &Value::Null {
                    None
                } else {
                    Some(bucket_key(value)?)
                };
                let key = encode_key(&hit.key)?;
                keyed.push((sort, key, hit));
            }
            keyed.sort_by(|a, b| nulls_last(&a.0, &b.0, *descending).then_with(|| a.1.cmp(&b.1)));
            hits = keyed.into_iter().map(|(_, _, hit)| hit).collect();
        }

        // The query's positive terms, with the slot of the query word each stands for.
        let terms = if ranked || !highlight.is_empty() || !snippets.is_empty() {
            SearchQuery::parse(&index, &request.query, true)?
                .analyze(&index)
                .map(|query| query.terms())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        if ranked {
            // Every match is ranked, never a truncated candidate set. Signals read only
            // the hit's own indexed terms, so both search paths order identically.
            let mut priority = settings.attribute_order.clone();
            priority.extend(
                index
                    .fields
                    .keys()
                    .filter(|field| !settings.attribute_order.contains(field))
                    .cloned(),
            );
            let mut keyed = Vec::with_capacity(hits.len());
            for hit in hits {
                self.charge(1)?;
                let stored = self
                    .working
                    .records
                    .get(&record_key(&table, &self.session.tenant, &hit.key)?)?
                    .ok_or(Error::Corruption)?
                    .clone();
                let (signals, work) = rank_signals(&index, &priority, &terms, &stored.derived);
                self.charge(work)?;
                let mut custom = Vec::with_capacity(settings.custom_ranking.len());
                for rank in &settings.custom_ranking {
                    let value = hit_value(&hit, &rank.field);
                    custom.push(if value == &Value::Null {
                        None
                    } else {
                        Some(bucket_key(value)?)
                    });
                }
                keyed.push((signals, custom, encode_key(&hit.key)?, hit));
            }
            keyed.sort_by(|a, b| {
                let mut order = std::cmp::Ordering::Equal;
                for rule in &settings.ranking {
                    order = order.then_with(|| match rule {
                        RankingRule::Typo => a.0.typos.cmp(&b.0.typos),
                        RankingRule::Attribute => a.0.attribute.cmp(&b.0.attribute),
                        RankingRule::Proximity => a.0.proximity.cmp(&b.0.proximity),
                        RankingRule::Exactness => b.0.exact.cmp(&a.0.exact),
                        RankingRule::Score => b.3.score.total_cmp(&a.3.score),
                    });
                }
                if settings.ranking.is_empty() {
                    order = b.3.score.total_cmp(&a.3.score);
                }
                for (position, rank) in settings.custom_ranking.iter().enumerate() {
                    order = order
                        .then_with(|| nulls_last(&a.1[position], &b.1[position], rank.descending));
                }
                order.then_with(|| a.2.cmp(&b.2))
            });
            hits = keyed.into_iter().map(|(_, _, _, hit)| hit).collect();
        }

        if let Some(field) = &distinct {
            // The best-ranked hit of each value stays; rows without a value all stay.
            let mut seen = BTreeSet::new();
            let mut kept = Vec::with_capacity(hits.len());
            for hit in hits {
                self.charge(1)?;
                let value = hit_value(&hit, field);
                if value == &Value::Null || seen.insert(bucket_key(value)?) {
                    kept.push(hit);
                }
            }
            hits = kept;
            total = hits.len() as u64;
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
        let mut page = Vec::new();
        for mut hit in hits.into_iter().skip(skip).take(limit) {
            self.charge(1)?;
            if let Some(stored) = hit.stored.take() {
                // The hit holds the current record (its posting is rewritten with every write
                // of it), so this reads it as `get` would without looking it up again: a
                // record kept in a run would otherwise be read and decrypted a second time.
                self.charge(1)?;
                self.policy(&request.table, false)?;
                let key = record_key(&table, &self.session.tenant, &hit.key)?;
                self.read_record(&request.table, &key);
                hit.row = self
                    .authorized(&table, &stored, false)?
                    .ok_or(Error::Corruption)?;
            }
            provenance = provenance.union(hit.row.provenance());
            let mut highlights = Vec::with_capacity(highlight.len());
            for field in &highlight {
                highlights.push(SearchHighlight {
                    field: field.clone(),
                    ranges: self
                        .located_words(&table, &index, &terms, &hit, field)?
                        .into_iter()
                        .filter(|word| word.2)
                        .map(|word| (word.0, word.1))
                        .collect(),
                });
            }
            let mut excerpts = Vec::with_capacity(snippets.len());
            for (field, length) in &snippets {
                let words = self.located_words(&table, &index, &terms, &hit, field)?;
                excerpts.push(snippet(field, &words, usize::from(*length)));
            }
            page.push(SearchResponseHit {
                hit,
                highlights,
                snippets: excerpts,
            });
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
        self.check_search_fields(&t, &i)?;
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
        if sees_whole_corpus(&t, &policy)
            && !force_reference
            && !self.working.totals.impacts_disabled
        {
            self.charge(1)?;
            self.read_tables.insert(t.name.clone());
            // A row holding the term in several fields counts once: union the postings.
            let mut holders: BTreeMap<String, imbl::OrdSet<Identity>> = BTreeMap::new();
            for f in &fields {
                let base = format!(
                    "{}{}:{f}:",
                    access_prefix(&t, &self.session.tenant, "text"),
                    i.name
                );
                let start = format!("{base}{prefix}");
                let mut entries = 0u64;
                for (entry, records) in self
                    .working
                    .totals
                    .impacts
                    .range(Identity::from(start.as_str())..)
                {
                    if !entry.starts_with(&start) {
                        break;
                    }
                    entries += 1;
                    let term = &entry[base.len()..];
                    if i.stop_words.contains(term) {
                        continue;
                    }
                    if fields.len() == 1 {
                        count(term, records.len() as u64)?;
                    } else {
                        let held = holders.entry(term.to_owned()).or_default();
                        held.extend(records.keys().cloned());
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
                    .get(&key)?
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

    /// Every word of one stored text field as `(start, end, matched)`, in scalar offsets.
    ///
    /// Each stored word is analyzed exactly as it was indexed and compared with the query's
    /// positive terms for that field, so stemmed, folded, prefix, wildcard and fuzzy matches
    /// are all located. Words of a phrase are located individually.
    fn located_words(
        &mut self,
        table: &Table,
        index: &SearchIndex,
        terms: &[SearchTerm],
        hit: &SearchHit,
        field: &str,
    ) -> Result<Vec<(usize, usize, bool)>> {
        let mut words = Vec::new();
        // A related field has no column on the hit: its text is read through the relation.
        let related = if related::related_field(field).is_some() {
            self.charge(1)?;
            let stored = self
                .working
                .records
                .get(&record_key(table, &self.session.tenant, &hit.key)?)?
                .ok_or(Error::Corruption)?;
            related::related_text(&self.working, table, index, &stored, field)?
        } else {
            None
        };
        let text = match (&related, field_value(&hit.row, field)) {
            (Some(text), _) => text.as_str(),
            (None, Value::Text(text)) => text.as_str(),
            _ => return Ok(words),
        };
        let analyzer = Analyzer::named(&index.analyzer)?;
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
            let matched = !index.stop_words.contains(&token)
                && scoped.iter().any(|term| term.matches(&token));
            words.push((scalar, scalar + word.chars().count(), matched));
        }
        Ok(words)
    }
}

/// Values ascending or descending, with rows that have no value after every other.
fn nulls_last(a: &Option<Vec<u8>>, b: &Option<Vec<u8>>, descending: bool) -> std::cmp::Ordering {
    match (a, b) {
        (Some(a), Some(b)) if descending => b.cmp(a),
        (Some(a), Some(b)) => a.cmp(b),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

/// The `length` consecutive words holding the most matches, earliest on a tie.
fn snippet(field: &str, words: &[(usize, usize, bool)], length: usize) -> SearchSnippet {
    let window = length.min(words.len());
    let count = |from: usize| words[from..from + window].iter().filter(|w| w.2).count();
    let mut best = (0, 0);
    if window > 0 {
        let mut matches = count(0);
        best = (0, matches);
        for from in 1..=words.len() - window {
            matches += usize::from(words[from + window - 1].2);
            matches -= usize::from(words[from - 1].2);
            if matches > best.1 {
                best = (from, matches);
            }
        }
    }
    let inside = &words[best.0..best.0 + window];
    SearchSnippet {
        field: field.into(),
        start: inside.first().map_or(0, |word| word.0),
        end: inside.last().map_or(0, |word| word.1),
        ranges: inside
            .iter()
            .filter(|word| word.2)
            .map(|word| (word.0, word.1))
            .collect(),
    }
}

/// What the ranking rules compare, read from one hit's own indexed terms.
#[derive(Debug, Default, PartialEq)]
pub(super) struct RankSignals {
    /// Edits needed, summed over the query words that matched.
    pub(super) typos: u32,
    /// Position of the most important field any query word matched in.
    pub(super) attribute: u32,
    /// Gaps between consecutive matched query words, each capped.
    pub(super) proximity: u32,
    /// Query words matched as a whole, unedited word.
    pub(super) exact: u32,
}

const PROXIMITY_CAP: usize = 8;

/// Ranking signals of one row, and the number of indexed words examined to find them.
///
/// ponytail: proximity adds the smallest gap of each consecutive pair of query words on
/// its own, so the sum can be lower than any single alignment of all words reaches. A
/// joint alignment is the upgrade if that ever misorders results that matter.
pub(super) fn rank_signals(
    index: &SearchIndex,
    priority: &[String],
    terms: &[SearchTerm],
    derived: &Derived,
) -> (RankSignals, u64) {
    struct Slot {
        typos: u32,
        exact: bool,
        /// Positions matched, per field in priority order.
        positions: Vec<Vec<usize>>,
    }
    let mut slots: BTreeMap<usize, Slot> = BTreeMap::new();
    let mut attribute = None;
    let mut work = 0u64;
    for (rank, field) in priority.iter().enumerate() {
        let Some(posting) = derived.terms.get(&format!("{}:{field}", index.name)) else {
            continue;
        };
        for term in terms
            .iter()
            .filter(|term| term.field.as_ref().is_none_or(|scope| scope == field))
        {
            for (word, positions) in posting {
                work += 1;
                if !term.matches(word) {
                    continue;
                }
                let whole = *word == term.word && term.kind != TermKind::Wildcard;
                let typos = match term.kind {
                    _ if whole => 0,
                    // Reached only through the prefix setting: a word still being typed.
                    TermKind::Fuzzy(edits) if !within_edits(&term.word, word, edits) => 0,
                    TermKind::Fuzzy(_) if within_edits(&term.word, word, 1) => 1,
                    TermKind::Fuzzy(_) => 2,
                    _ => 0,
                };
                let slot = slots.entry(term.slot).or_insert_with(|| Slot {
                    typos: u32::MAX,
                    exact: false,
                    positions: vec![Vec::new(); priority.len()],
                });
                slot.typos = slot.typos.min(typos);
                slot.exact |= whole;
                slot.positions[rank].extend(positions);
                attribute.get_or_insert(rank as u32);
            }
        }
    }
    let mut signals = RankSignals {
        attribute: attribute.unwrap_or(0),
        ..RankSignals::default()
    };
    // Several words can match one slot, so its positions are sorted before pairing.
    for slot in slots.values_mut() {
        signals.typos += slot.typos;
        signals.exact += u32::from(slot.exact);
        slot.positions
            .iter_mut()
            .for_each(|field| field.sort_unstable());
    }
    let matched: Vec<&Slot> = slots.values().collect();
    for pair in matched.windows(2) {
        let mut gap = PROXIMITY_CAP;
        for (a, b) in pair[0].positions.iter().zip(&pair[1].positions) {
            // One pass over both sorted lists: the work is linear in the row, never the
            // product of two long position lists.
            work += (a.len() + b.len()) as u64;
            let (mut i, mut j) = (0, 0);
            while i < a.len() && j < b.len() && gap > 0 {
                gap = gap.min(a[i].abs_diff(b[j]));
                if a[i] < b[j] {
                    i += 1;
                } else {
                    j += 1;
                }
            }
        }
        signals.proximity += gap as u32;
    }
    (signals, work)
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

fn all_distinct<'a>(names: impl IntoIterator<Item = &'a String>) -> bool {
    let mut seen = BTreeSet::new();
    names.into_iter().all(|name| seen.insert(name))
}

/// Bounds every stored setting against the table's columns and the index's own fields,
/// and stores exempt words in analyzed form. Run on create, on update and on catalog load.
pub(super) fn validate_settings(columns: &[Column], index: &mut SearchIndex) -> Result<()> {
    let bad = |what: &str| Err(Error::Validation(format!("search settings: {what}")));
    let column = |name: &str| columns.iter().find(|column| column.name == name);
    let indexed = |name: &String| index.fields.contains_key(name);
    let settings = &index.settings;

    if settings.facets.len() > MAX_FACETS || !all_distinct(settings.facets.iter().map(|f| &f.field))
    {
        return bad("at most 16 facets, each field once");
    }
    for facet in &settings.facets {
        let Some(column) = column(&facet.field) else {
            return bad("facet column");
        };
        if facet.size == 0 || facet.size > MAX_FACET_SIZE {
            return bad("facet size 1..1000");
        }
        if let FacetKind::Histogram { interval } = facet.kind
            && (interval <= 0 || !matches!(column.data_type, DataType::Int | DataType::Timestamp))
        {
            return bad("histogram needs a positive interval on an integer or timestamp column");
        }
    }

    let typo = &settings.typo;
    if typo.min_len_one == 0 || typo.min_len_one > typo.min_len_two || typo.min_len_two > 64 {
        return bad("typo word lengths 1 <= one <= two <= 64");
    }
    // An unscoped tolerant term is split per field when some fields stay exact.
    if !typo.disabled_fields.iter().all(indexed)
        || (!typo.disabled_fields.is_empty() && index.fields.len() > 32)
    {
        return bad("typo-disabled fields must be index fields, of at most 32");
    }
    if typo.exempt_words.len() > 1_000 {
        return bad("at most 1000 exempt words");
    }
    let mut exempt = BTreeSet::new();
    for word in &typo.exempt_words {
        let mut words = analyze(&index.analyzer, word)?;
        if word.len() > 256 || words.len() != 1 {
            return bad("exempt word must analyze to one word of at most 256 bytes");
        }
        exempt.insert(words.remove(0));
    }

    if settings.ranking.len() > 5
        || settings.ranking.iter().collect::<BTreeSet<_>>().len() != settings.ranking.len()
    {
        return bad("each ranking rule at most once");
    }
    if !settings.attribute_order.iter().all(indexed) || !all_distinct(&settings.attribute_order) {
        return bad("attribute order must list index fields once");
    }
    let rankable = |name: &str| column(name).is_some_and(|column| orderable(&column.data_type));
    if settings.custom_ranking.len() > 8
        || !all_distinct(settings.custom_ranking.iter().map(|rank| &rank.field))
        || !settings
            .custom_ranking
            .iter()
            .all(|rank| rankable(&rank.field))
    {
        return bad("at most 8 custom ranking columns of an ordered type, each once");
    }
    if settings
        .distinct
        .as_ref()
        .is_some_and(|field| !rankable(field))
    {
        return bad("distinct column of an ordered type");
    }
    if settings
        .default_sort
        .as_ref()
        .is_some_and(|rank| !rankable(&rank.field))
    {
        return bad("default sort column of an ordered type");
    }
    if settings.snippets.len() > MAX_SNIPPETS
        || !settings.snippets.keys().all(indexed)
        || settings
            .snippets
            .values()
            .any(|words| !(1..=MAX_SNIPPET_WORDS).contains(words))
    {
        return bad("at most 16 snippet fields of the index, 1..200 words");
    }
    if settings
        .default_limit
        .is_some_and(|limit| limit == 0 || limit > MAX_PAGE)
    {
        return bad("default page size 1..1000");
    }
    if settings.default_highlight.len() > 16
        || !settings.default_highlight.iter().all(indexed)
        || !all_distinct(&settings.default_highlight)
    {
        return bad("default highlight must list at most 16 index fields once");
    }
    index.settings.typo.exempt_words = exempt;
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
    /// A quoted phrase with its optional `field:` prefix and its `~slop`.
    Phrase(Option<String>, String, usize),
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
            let mut after = &rest[close + 1..];
            // `"a b"~2`: up to two more positions between the words than the phrase has.
            let mut slop = 0;
            if let Some(tail) = after.strip_prefix('~') {
                let digits =
                    tail.len() - tail.trim_start_matches(|c: char| c.is_ascii_digit()).len();
                slop = tail[..digits]
                    .parse()
                    .ok()
                    .filter(|slop| *slop <= 16)
                    .ok_or_else(|| Error::Validation("search phrase slop 0..16".into()))?;
                after = &tail[digits..];
            }
            if !after.is_empty() && !after.starts_with(|c: char| c.is_whitespace() || c == ')') {
                return Err(Error::Validation("text after a search phrase".into()));
            }
            lexemes.push(Lexeme::Phrase(
                field,
                rest[open + 1..close].to_owned(),
                slop,
            ));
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
    /// Apply the index's typo and prefix settings to plain words.
    settings: bool,
    /// The raw query ends in a word, not whitespace: its last word may still be typed.
    open_ended: bool,
    negated: usize,
    slots: usize,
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
        self.negated += 1;
        let parsed = self.nested(|parser| Ok(SearchQuery::Not(Box::new(parser.not()?))));
        self.negated -= 1;
        parsed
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
            Lexeme::Phrase(field, text, slop) => {
                let words: Vec<String> = text
                    .unicode_words()
                    .map(|word| self.analyzer.word(word))
                    .collect();
                let slot = self.slots;
                self.slots += words.len();
                Ok(SearchQuery::Phrase {
                    field: field.clone(),
                    words,
                    slot,
                    slop: *slop,
                })
            }
            Lexeme::Word(chunk) => {
                let chunk = chunk.clone();
                let slot = self.slots;
                self.slots += 1;
                let last = self.position == self.lexemes.len() && self.open_ended;
                self.word(&chunk, slot, last)
            }
            _ => Err(Error::Validation("misplaced search operator".into())),
        }
    }

    /// `[field:]text[*][~[N]][^boost]`, where `text` may hold `*` and `?`.
    fn word(&self, chunk: &str, slot: usize, last: bool) -> Result<SearchQuery> {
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
            // A dotted scope is a field only when the index has that related field.
            Some((field, body))
                if valid_name(field)
                    || (related::related_field(field).is_some()
                        && self.index.fields.contains_key(field)) =>
            {
                (Some(field.to_owned()), body)
            }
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
        let term = |field: Option<String>, word: String, kind, prefix| {
            SearchQuery::Term(SearchTerm {
                field,
                word,
                kind,
                boost,
                prefix,
                slot,
            })
        };
        // A plain word carries no operator of its own, so the index's settings may widen it.
        let plain = kind == TermKind::Exact;
        let settings = &self.index.settings;
        let widen = plain && self.settings && self.negated == 0;
        let typo = &settings.typo;
        let length = word.chars().count();
        let edits = if !widen
            || !typo.enabled
            || typo.exempt_words.contains(&word)
            || length < usize::from(typo.min_len_one)
        {
            0
        } else if length < usize::from(typo.min_len_two) {
            1
        } else {
            2
        };
        let tolerant = |edits| match edits {
            0 => TermKind::Exact,
            edits => TermKind::Fuzzy(edits),
        };
        let prefixed = widen
            && match settings.prefix {
                PrefixMode::None => false,
                PrefixMode::Last => last,
                PrefixMode::All => true,
            }
            // Elsewhere a stop word is dropped; one still being typed may yet be longer.
            && (last || !self.index.stop_words.contains(&word));
        let prefix = prefixed
            .then(|| {
                body.unicode_words()
                    .next()
                    .map(|word| self.analyzer.pattern(word))
            })
            .flatten();
        let exact_only = |field: &String| typo.disabled_fields.contains(field);
        let mut query = match &field {
            // Fields that stay exact split an unscoped tolerant word into one term per
            // field. Scores are unchanged: statistics are already kept per field and term.
            None if edits > 0 && !typo.disabled_fields.is_empty() => self
                .index
                .fields
                .keys()
                .map(|field| {
                    let edits = if exact_only(field) { 0 } else { edits };
                    term(
                        Some(field.clone()),
                        word.clone(),
                        tolerant(edits),
                        prefix.clone(),
                    )
                })
                .reduce(|a, b| SearchQuery::Or(Box::new(a), Box::new(b)))
                .ok_or_else(|| Error::Validation("search index definition".into()))?,
            Some(scope) if exact_only(scope) => {
                term(field.clone(), word.clone(), TermKind::Exact, prefix)
            }
            _ if plain => term(field.clone(), word.clone(), tolerant(edits), prefix),
            _ => term(field.clone(), word.clone(), kind, None),
        };
        // Synonyms widen a plain word to its alternatives; each is scored as its own term.
        if plain && let Some(alternatives) = self.index.synonyms.get(&word) {
            for alternative in alternatives {
                query = SearchQuery::Or(
                    Box::new(query),
                    Box::new(term(
                        field.clone(),
                        alternative.clone(),
                        TermKind::Exact,
                        None,
                    )),
                );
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
    ///
    /// With `settings`, plain words outside phrases and negations also follow the index's
    /// typo tolerance and prefix mode; `word~0` keeps one word exact.
    pub(super) fn parse(index: &SearchIndex, query: &str, settings: bool) -> Result<Self> {
        let open_ended = !query.ends_with(char::is_whitespace);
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
            settings,
            open_ended,
            negated: 0,
            slots: 0,
        };
        let parsed = parser.or()?;
        if parser.position != parser.lexemes.len() {
            return Err(Error::Validation("unbalanced search parenthesis".into()));
        }
        Ok(parsed)
    }
}
