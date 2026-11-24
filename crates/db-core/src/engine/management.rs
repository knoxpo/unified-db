use super::*;

pub(super) fn decode_scope(id: &str) -> Result<(String, String)> {
    let (length, value) = id.split_once(':').ok_or(Error::Corruption)?;
    let length: usize = length.parse().map_err(|_| Error::Corruption)?;
    Ok((
        value.get(..length).ok_or(Error::Corruption)?.into(),
        value.get(length..).ok_or(Error::Corruption)?.into(),
    ))
}

impl Transaction {
    pub(super) fn require_management(&self) -> Result<()> {
        self.check_epoch()?;
        if self.session.admin {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }
    pub fn capabilities(&self) -> Result<Capabilities> {
        self.check_epoch()?;
        Ok(Capabilities {
            studio_version: 4,
            principal: self.session.principal.clone(),
            tenant: self.session.tenant.clone(),
            admin: self.session.admin,
            limits: self.database.limits.clone(),
            features: [
                "hierarchy_management",
                "system_catalog",
                "namespaces",
                "cache_ttl",
                "catalog",
                "records",
                "graph",
                "search",
                "search_request",
                "search_suggest",
                "interval",
                "date_time",
                "time_precision",
                "json",
                "routines",
                "indexes",
                "roles",
                "migrations",
                "transactions",
                "telemetry",
                "object_storage",
            ]
            .map(str::to_string)
            .to_vec(),
        })
    }
    pub fn admin_catalog(&self) -> Result<AdminCatalog> {
        self.require_management()?;
        let mut grants = Vec::new();
        for (id, resources) in &self.working.grants {
            let (principal, tenant) = decode_scope(id)?;
            for (resource, policy) in resources {
                grants.push(PrincipalGrant {
                    principal: principal.clone(),
                    tenant: tenant.clone(),
                    resource: resource.clone(),
                    policy: policy.clone(),
                });
            }
        }
        let mut memberships = Vec::new();
        for (id, roles) in &self.working.memberships {
            let (principal, tenant) = decode_scope(id)?;
            memberships.push(Membership {
                principal,
                tenant,
                roles: roles.clone(),
            });
        }
        Ok(AdminCatalog {
            namespaces: self.working.namespaces.as_ref().clone(),
            catalog_epoch: self.working.catalog_epoch,
            security_epoch: self.working.security_epoch,
            tables: self.working.tables.values().cloned().collect(),
            routines: self.working.routines.values().cloned().collect(),
            triggers: self.working.triggers.as_ref().clone(),
            schemas: self.working.schemas.as_ref().clone(),
            named_types: self.working.named_types.as_ref().clone(),
            grants,
            roles: self.working.roles.values().cloned().collect(),
            memberships,
            routine_sources: self.working.routine_sources.as_ref().clone(),
            routine_kinds: BTreeMap::new(),
            routine_source_stale: self.working.routine_source_stale.as_ref().clone(),
        })
    }
    /// Only the trusted compiler records source after registering the matching definition.
    pub fn set_routine_source(&mut self, name: &str, source: String) -> Result<()> {
        self.database.require_writable()?;
        self.require_management()?;
        self.routine(name)?;
        if source.len() > 1024 * 1024 {
            return Err(Error::ResourceLimit("routine source bytes".into()));
        }
        self.working.routine_sources.insert(name.into(), source);
        self.working.routine_source_stale.remove(name);
        self.routine_metadata = true;
        Ok(())
    }
    pub fn drop_trigger(&mut self, name: &str) -> Result<()> {
        self.statement(|tx| {
            tx.require_management()?;
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            let before = tx.working.triggers.len();
            tx.working.triggers.retain(|t| t.name != name);
            if before == tx.working.triggers.len() {
                return Err(Error::NotFound);
            }
            tx.routine_metadata = true;
            Ok(())
        })
    }
    pub fn drop_routine(&mut self, name: &str, cascade: bool) -> Result<()> {
        self.statement(|tx| {
            tx.require_management()?;
            tx.routine(name)?;
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            let mut removing = BTreeSet::from([name.to_string()]);
            loop {
                let before = removing.len();
                for routine in tx.working.routines.values() {
                    if !removing.contains(&routine.name)
                        && !dependencies::called_routines(&routine.body)?.is_disjoint(&removing)
                    {
                        removing.insert(routine.name.clone());
                    }
                }
                if removing.len() == before {
                    break;
                }
            }
            if !cascade
                && (removing.len() > 1
                    || tx
                        .working
                        .triggers
                        .iter()
                        .any(|t| removing.contains(&t.routine)))
            {
                return Err(Error::Constraint);
            }
            // Policy expressions cannot be dropped implicitly: doing so can broaden access.
            for grants in tx
                .working
                .grants
                .values()
                .chain(tx.working.roles.values().map(|r| &r.grants))
            {
                for policy in grants.values() {
                    let references = policy
                        .using
                        .iter()
                        .chain(policy.check.iter())
                        .map(dependencies::expression_routines)
                        .collect::<Result<Vec<_>>>()?;
                    if references.iter().any(|calls| !calls.is_disjoint(&removing)) {
                        return Err(Error::Validation(
                            "routine is used by an access policy; revoke that grant first".into(),
                        ));
                    }
                }
            }
            tx.working
                .triggers
                .retain(|t| !removing.contains(&t.routine));
            for name in removing {
                tx.working.routines.remove(&name);
                tx.working.routine_sources.remove(&name);
                tx.working.routine_source_stale.remove(&name);
                for grants in tx.working.grants.values_mut() {
                    grants.remove(&format!("@routine:{name}"));
                }
                for role in tx.working.roles.values_mut() {
                    role.grants.remove(&format!("@routine:{name}"));
                }
            }
            tx.routine_metadata = true;
            tx.security = true;
            Ok(())
        })
    }
    pub fn graph_explore(
        &mut self,
        edge_table: &str,
        start: &Key,
        hops: usize,
        inbound: bool,
    ) -> Result<GraphView> {
        self.statement(|tx| {
            if hops > 8 {
                return Err(Error::ResourceLimit("graph hops 0..8".into()));
            }
            let table = tx.readable_table(edge_table)?;
            let definition = table
                .edge
                .clone()
                .ok_or_else(|| Error::Validation("edge collection required".into()))?;
            for field in table
                .primary_key
                .iter()
                .chain(&definition.from_columns)
                .chain(&definition.to_columns)
            {
                tx.check_field(edge_table, field)?;
            }
            for name in [&definition.from_table, &definition.to_table] {
                let t = tx.readable_table(name)?;
                for key in &t.primary_key {
                    tx.check_field(name, key)?;
                }
            }
            let source = if inbound {
                &definition.to_table
            } else {
                &definition.from_table
            };
            let Some(row) = tx.get(source, start)? else {
                return Ok(GraphView::default());
            };
            let edges = tx.scan(edge_table)?;
            let mut result = GraphView::default();
            result.nodes.push(GraphNode {
                table: source.clone(),
                key: start.clone(),
                row: row.values(),
            });
            let mut seen = BTreeSet::from([(source.clone(), encode_key(start)?)]);
            let mut edge_seen = BTreeSet::new();
            let mut queue = VecDeque::from([(source.clone(), start.clone(), 0)]);
            while let Some((name, key, depth)) = queue.pop_front() {
                if depth >= hops {
                    continue;
                }
                for edge in &edges.rows {
                    tx.charge(1)?;
                    let row = edge.values();
                    let from = definition
                        .from_columns
                        .iter()
                        .map(|c| row.get(c).cloned().ok_or(Error::Denied))
                        .collect::<Result<Key>>()?;
                    let to = definition
                        .to_columns
                        .iter()
                        .map(|c| row.get(c).cloned().ok_or(Error::Denied))
                        .collect::<Result<Key>>()?;
                    let (parent, a, child, b) = if inbound {
                        (&definition.to_table, &to, &definition.from_table, &from)
                    } else {
                        (&definition.from_table, &from, &definition.to_table, &to)
                    };
                    if &name != parent || &key != a {
                        continue;
                    }
                    let Some(child_row) = tx.get(child, b)? else {
                        continue;
                    };
                    let edge_key = table.key(&row)?;
                    let identity = encode_key(&edge_key)?;
                    if seen.len() >= 200 && !seen.contains(&(child.clone(), encode_key(b)?))
                        || edge_seen.len() >= 500 && !edge_seen.contains(&identity)
                    {
                        result.partial = true;
                        return Ok(result);
                    }
                    if edge_seen.insert(identity) {
                        result.edges.push(GraphEdge {
                            table: edge_table.into(),
                            key: edge_key,
                            from_table: definition.from_table.clone(),
                            from: from.clone(),
                            to_table: definition.to_table.clone(),
                            to: to.clone(),
                            row,
                        });
                    }
                    if seen.insert((child.clone(), encode_key(b)?)) {
                        result.nodes.push(GraphNode {
                            table: child.clone(),
                            key: b.clone(),
                            row: child_row.values(),
                        });
                        queue.push_back((child.clone(), b.clone(), depth + 1));
                    }
                }
            }
            Ok(result)
        })
    }
    /// Only expose graph topology when all endpoint identities are readable.
    pub fn graph_catalog(&self) -> Result<Vec<GraphDefinition>> {
        self.check_epoch()?;
        let mut definitions = Vec::new();
        for table in self.tables() {
            let Some(edge) = &table.edge else { continue };
            let readable = (|| -> Result<()> {
                for field in table
                    .primary_key
                    .iter()
                    .chain(&edge.from_columns)
                    .chain(&edge.to_columns)
                {
                    self.check_field(&table.name, field)?;
                }
                for name in [&edge.from_table, &edge.to_table] {
                    let endpoint = self.readable_table(name)?;
                    for field in &endpoint.primary_key {
                        self.check_field(name, field)?;
                    }
                }
                Ok(())
            })();
            if readable.is_ok() {
                definitions.push(GraphDefinition {
                    table: table.name,
                    edge: edge.clone(),
                });
            }
        }
        Ok(definitions)
    }
}

impl Database {
    /// The sequence of the last commit. Cheap, unlike `status`, which counts the records:
    /// for callers that recompute a whole-database figure only after something changed.
    pub fn commit_sequence(&self, session: &Session) -> Result<u64> {
        self.admin(session)?;
        Ok(self
            .inner
            .lock()
            .map_err(|_| Error::StorageUnavailable)?
            .state
            .sequence)
    }
    pub fn collection_usage(&self, session: &Session) -> Result<Vec<CollectionUsage>> {
        self.admin(session)?;
        // The walk below reads every record, decoding the ones kept in runs. It runs on a
        // pinned snapshot, not under the lock every request and commit takes; the server
        // walks again only after a commit, and then at most every 30 seconds.
        let state = self
            .inner
            .lock()
            .map_err(|_| Error::StorageUnavailable)?
            .state
            .clone();
        let mut result = BTreeMap::new();
        for table in state.tables.values() {
            result.insert(
                table.name.clone(),
                CollectionUsage {
                    table: table.name.clone(),
                    storage: format!("{:?}", table.storage),
                    ..Default::default()
                },
            );
        }
        fn sizes(value: &Value) -> (u64, u64) {
            match value {
                Value::Json(v) => (0, v.to_string().len() as u64),
                Value::Array(a) => a.iter().map(sizes).fold((32, 0), |(a, b), (c, d)| {
                    (a.saturating_add(c), b.saturating_add(d))
                }),
                Value::Text(v) => (v.len() as u64, 0),
                Value::Bytes(v) => (v.len() as u64, 0),
                _ => (32, 0),
            }
        }
        for row in state.records.values() {
            let row = row?;
            let table = &state.tables[&row.table];
            let usage = result.get_mut(&row.table).ok_or(Error::Corruption)?;
            usage.records += 1;
            for (name, value) in &row.row {
                let (base, json) = sizes(value);
                usage.base_bytes = usage
                    .base_bytes
                    .saturating_add(name.len() as u64)
                    .saturating_add(base);
                usage.json_bytes = usage.json_bytes.saturating_add(json);
            }
            for entry in &row.derived.ordered {
                let target = if table
                    .json_indexes
                    .iter()
                    .any(|i| entry.starts_with(&format!("{}:", i.name)))
                {
                    &mut usage.json_index_bytes
                } else {
                    &mut usage.ordered_index_bytes
                };
                *target = target.saturating_add(entry.len() as u64);
            }
            for (index, terms) in &row.derived.terms {
                usage.search_index_bytes =
                    usage.search_index_bytes.saturating_add(index.len() as u64);
                for (term, positions) in terms {
                    usage.search_index_bytes = usage
                        .search_index_bytes
                        .saturating_add(term.len() as u64)
                        .saturating_add(positions.len() as u64 * 8);
                }
            }
            usage.search_index_bytes = usage.search_index_bytes.saturating_add(
                row.derived
                    .lengths
                    .keys()
                    .map(|k| k.len() as u64 + 8)
                    .sum::<u64>(),
            );
            usage.adjacency_bytes = usage.adjacency_bytes.saturating_add(
                row.derived
                    .adjacency
                    .iter()
                    .map(|s| s.len() as u64)
                    .sum::<u64>(),
            );
        }
        Ok(result.into_values().collect())
    }
}
