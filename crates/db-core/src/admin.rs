//! Typed management contracts shared by the core, protocol, and Studio.
use crate::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum HierarchyAction {
    Rename { new_name: String },
    Delete { cascade: bool },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HierarchyPreview {
    pub token: String,
    pub sequence: u64,
    pub affected: Vec<String>,
    pub warnings: Vec<String>,
    pub blocked: Vec<String>,
    pub records: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseInfo {
    pub name: String,
    pub is_default: bool,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Role {
    pub tenant: String,
    pub name: String,
    pub parents: BTreeSet<String>,
    pub grants: BTreeMap<String, AccessPolicy>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrincipalGrant {
    pub principal: String,
    pub tenant: String,
    pub resource: String,
    pub policy: AccessPolicy,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Membership {
    pub principal: String,
    pub tenant: String,
    pub roles: BTreeSet<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RoleChange {
    Save(Role),
    Remove { tenant: String, name: String },
    Membership(Membership),
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capabilities {
    pub studio_version: u16,
    pub principal: String,
    pub tenant: String,
    pub admin: bool,
    pub limits: Limits,
    pub features: Vec<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdminCatalog {
    #[serde(default = "crate::default_namespaces")]
    pub namespaces: BTreeSet<String>,
    pub catalog_epoch: u64,
    pub security_epoch: u64,
    pub tables: Vec<Table>,
    pub routines: Vec<Routine>,
    pub triggers: Vec<Trigger>,
    pub schemas: BTreeMap<String, BTreeMap<u64, serde_json::Value>>,
    pub named_types: BTreeMap<String, DataType>,
    pub grants: Vec<PrincipalGrant>,
    pub roles: Vec<Role>,
    pub memberships: Vec<Membership>,
    pub routine_sources: BTreeMap<String, String>,
    #[serde(default)]
    pub routine_kinds: BTreeMap<String, String>,
    #[serde(default)]
    pub routine_source_stale: BTreeSet<String>,
}

/// Trusted host metadata, projected into a sealed catalog; never an authority store.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemPrincipal {
    pub principal: String,
    pub tenant: String,
    pub administrator: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectiveAccess {
    pub source: String,
    pub roles: Vec<String>,
    pub candidates: Vec<AccessPolicy>,
    pub denied_fields: BTreeSet<String>,
    pub denied_paths: BTreeMap<String, Vec<String>>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyCheck {
    pub principal: String,
    pub tenant: String,
    pub resource: String,
    pub write: bool,
    pub old: Option<Row>,
    pub new: Option<Row>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyDecision {
    pub allowed: bool,
    pub access: EffectiveAccess,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SchemaChange {
    RenameNamespace {
        name: String,
        new_name: String,
    },
    DropNamespace {
        name: String,
    },
    RenameTable {
        table: String,
        new_name: String,
    },
    AddColumn {
        table: String,
        column: Column,
        default: Option<Value>,
    },
    RenameColumn {
        table: String,
        column: String,
        new_name: String,
    },
    AlterColumn {
        table: String,
        column: String,
        data_type: Option<DataType>,
        nullable: Option<bool>,
        conversion: Option<Expr>,
    },
    DropColumn {
        table: String,
        column: String,
    },
    DropTable {
        table: String,
    },
    Constraints {
        table: String,
        primary_key: Vec<String>,
        unique: Vec<Vec<String>>,
        foreign_keys: Vec<ForeignKey>,
        checks: Vec<Expr>,
    },
    /// Sets, replaces or removes the graph endpoints of an existing collection. Existing
    /// rows are revalidated against the new endpoints and adjacency is rebuilt; removing
    /// the definition keeps the records.
    Edge {
        table: String,
        edge: Option<EdgeType>,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchemaMigration {
    pub catalog_epoch: u64,
    pub security_epoch: u64,
    pub changes: Vec<SchemaChange>,
    pub cascade: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationPreview {
    pub catalog_epoch: u64,
    pub security_epoch: u64,
    pub affected: Vec<String>,
    pub warnings: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphNode {
    pub table: String,
    pub key: Key,
    pub row: Row,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphEdge {
    pub table: String,
    pub key: Key,
    pub from_table: String,
    pub from: Key,
    pub to_table: String,
    pub to: Key,
    pub row: Row,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GraphView {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub partial: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphDefinition {
    pub table: String,
    pub edge: EdgeType,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CollectionUsage {
    pub table: String,
    pub storage: String,
    pub records: u64,
    pub base_bytes: u64,
    pub json_bytes: u64,
    pub ordered_index_bytes: u64,
    pub json_index_bytes: u64,
    pub search_index_bytes: u64,
    pub adjacency_bytes: u64,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResourceSample {
    pub sampled_unix_ms: u64,
    pub cpu_percent: Option<f32>,
    pub logical_cores: Option<usize>,
    pub rss_bytes: Option<u64>,
    pub system_total_bytes: Option<u64>,
    pub system_available_bytes: Option<u64>,
    pub admission_limit_bytes: u64,
    pub disk_total_bytes: Option<u64>,
    pub disk_available_bytes: Option<u64>,
    pub database_bytes: Option<u64>,
    pub wal_bytes: Option<u64>,
    pub checkpoint_bytes: Option<u64>,
    pub active_connections: u64,
    pub max_connections: u64,
    pub active_transactions: u64,
    pub collections: Vec<CollectionUsage>,
    pub operations: BTreeMap<String, OperationUsage>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OperationUsage {
    pub requests: u64,
    pub errors: u64,
    pub elapsed_micros: u64,
}
