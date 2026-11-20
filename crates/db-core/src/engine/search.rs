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
    pub provenance: Provenance,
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
    fn field(&self) -> &str {
        match self {
            Self::Equals { field, .. } | Self::In { field, .. } | Self::Range { field, .. } => {
                field
            }
        }
    }

    /// NULL satisfies no filter, as in SQL comparisons.
    fn accepts(&self, row: &LabeledRow) -> Result<bool> {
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
            || request.filters.len() > 64
            || request.highlight.len() > 16
            || (request.after.is_some() && request.offset != 0)
        {
            return Err(Error::ResourceLimit(
                "search page, facets, filters or highlight fields".into(),
            ));
        }
        let table = self.table(&request.table)?;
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
            }
        }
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

        // ponytail: filters run over the scored matches. Push them into candidate
        // selection once a workload shows selective filters over broad text queries.
        let (results, _) = self.search_inner(
            &request.table,
            &request.index,
            &request.query,
            usize::MAX,
            false,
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
            });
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
        let mut page = Vec::new();
        for hit in hits.into_iter().skip(skip).take(request.limit) {
            self.charge(1)?;
            provenance = provenance.union(hit.row.provenance());
            let highlights =
                self.search_highlights(&index, &request.query, &hit, &request.highlight)?;
            page.push(SearchResponseHit { hit, highlights });
        }
        Ok(SearchResponse {
            hits: page,
            total,
            facets,
            provenance,
        })
    }

    /// Filled in with the analyzer work: locating query words in the stored text.
    fn search_highlights(
        &mut self,
        _index: &SearchIndex,
        _query: &str,
        _hit: &SearchHit,
        fields: &[String],
    ) -> Result<Vec<SearchHighlight>> {
        if fields.is_empty() {
            return Ok(Vec::new());
        }
        Err(Error::Unsupported("search highlighting".into()))
    }
}
