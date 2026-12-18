//! Values and settings the schema model carries. Their JSON forms are part of the model a
//! generated client embeds, so variant and field names here are a wire format.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// A literal a schema file can write as a default.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Decimal { coefficient: i128, scale: u32 },
    Float(f64),
    Text(String),
    Json(serde_json::Value),
}
impl Serialize for Value {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::{Error as _, SerializeStructVariant};
        match self {
            Self::Null => s.serialize_unit_variant("Value", 0, "Null"),
            Self::Bool(v) => s.serialize_newtype_variant("Value", 1, "Bool", v),
            Self::Int(v) => s.serialize_newtype_variant("Value", 2, "Int", v),
            Self::Decimal { coefficient, scale } => {
                let mut v = s.serialize_struct_variant("Value", 3, "Decimal", 2)?;
                v.serialize_field("coefficient", coefficient)?;
                v.serialize_field("scale", scale)?;
                v.end()
            }
            // JSON has no spelling for NaN or infinity; refuse rather than write null.
            Self::Float(v) if !v.is_finite() => Err(S::Error::custom("nonfinite float")),
            Self::Float(v) => s.serialize_newtype_variant("Value", 4, "Float", v),
            Self::Text(v) => s.serialize_newtype_variant("Value", 5, "Text", v),
            Self::Json(v) => s.serialize_newtype_variant("Value", 10, "Json", v),
        }
    }
}

/// `@@memory` models are `MemoryOnly`: on PostgreSQL an unlogged table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StoragePolicy {
    Durable,
    MemoryOnly,
}

/// What happens to referencing rows when the referenced row is deleted. Updates of a
/// referenced key are always restricted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReferentialAction {
    #[default]
    Restrict,
    Cascade,
    SetNull,
    /// `NO ACTION`: refused like Restrict, but checked at the end of the statement, so a
    /// statement that deletes the parent and its children together passes. PostgreSQL's default.
    NoAction,
}

/// Query-time behavior of a search index. The default value changes nothing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchSettings {
    /// Facets a request can ask for as configured.
    pub facets: Vec<FacetSetting>,
    pub typo: TypoTolerance,
    pub prefix: PrefixMode,
    /// Applied in order before custom ranking and the primary key. Empty means score only.
    pub ranking: Vec<RankingRule>,
    /// Index fields from most to least important, for the attribute rule. Unlisted fields
    /// follow in name order.
    pub attribute_order: Vec<String>,
    pub custom_ranking: Vec<CustomRank>,
    /// Keep only the best-ranked hit per value of this column.
    pub distinct: Option<String>,
    /// Index field to excerpt length in words.
    pub snippets: BTreeMap<String, u16>,
    pub default_limit: Option<usize>,
    pub default_highlight: Vec<String>,
    /// Order of the hits when a request names none; without it, the score.
    pub default_sort: Option<CustomRank>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FacetSetting {
    pub field: String,
    #[serde(default)]
    pub kind: FacetKind,
    #[serde(default = "default_facet_size")]
    pub size: usize,
    #[serde(default)]
    pub order: FacetOrder,
}
fn default_facet_size() -> usize {
    10
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FacetKind {
    #[default]
    Terms,
    Histogram {
        interval: i64,
    },
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FacetOrder {
    /// Most frequent first.
    #[default]
    Count,
    /// By value ascending.
    Alpha,
}
/// Lets a plain query word match indexed words within one or two single-character edits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypoTolerance {
    pub enabled: bool,
    /// Shortest word, in characters, that may match with one edit.
    pub min_len_one: u8,
    /// Shortest word that may match with two edits.
    pub min_len_two: u8,
    /// Index fields that only match exactly.
    pub disabled_fields: BTreeSet<String>,
    /// Words that only match exactly, stored in analyzed form.
    pub exempt_words: BTreeSet<String>,
}
impl Default for TypoTolerance {
    fn default() -> Self {
        Self {
            enabled: false,
            min_len_one: 4,
            min_len_two: 8,
            disabled_fields: BTreeSet::new(),
            exempt_words: BTreeSet::new(),
        }
    }
}
/// Which plain query words also match as the start of a longer indexed word.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrefixMode {
    #[default]
    None,
    /// The final word, while the query does not end in whitespace.
    Last,
    All,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RankingRule {
    /// Fewer edits first.
    Typo,
    /// A match in a more important field first.
    Attribute,
    /// Query words closer together first.
    Proximity,
    /// More whole-word, unedited matches first.
    Exactness,
    /// Higher score first.
    Score,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomRank {
    pub field: String,
    #[serde(default)]
    pub descending: bool,
}
