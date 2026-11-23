use super::*;

fn check_roles(roles: &BTreeMap<String, Role>) -> Result<()> {
    role_heights(roles).map(|_| ())
}

fn role_heights(roles: &BTreeMap<String, Role>) -> Result<BTreeMap<String, usize>> {
    fn visit(
        role: &Role,
        roles: &BTreeMap<String, Role>,
        path: &mut BTreeSet<String>,
        heights: &mut BTreeMap<String, usize>,
        depth: usize,
    ) -> Result<usize> {
        if depth > 16 {
            return Err(Error::ResourceLimit("role inheritance depth 16".into()));
        }
        let id = scope(&role.name, &role.tenant);
        if let Some(height) = heights.get(&id) {
            if depth + height - 1 > 16 {
                return Err(Error::ResourceLimit("role inheritance depth 16".into()));
            }
            return Ok(*height);
        }
        if !path.insert(id.clone()) {
            return Err(Error::Validation("role inheritance cycle".into()));
        }
        let mut height = 1;
        for parent in &role.parents {
            let parent = roles.get(&scope(parent, &role.tenant)).ok_or_else(|| {
                Error::Validation("parent role must exist in the same tenant".into())
            })?;
            height = height.max(1 + visit(parent, roles, path, heights, depth + 1)?);
        }
        path.remove(&id);
        heights.insert(id, height);
        Ok(height)
    }
    if roles.len() > 10_000 {
        return Err(Error::ResourceLimit("roles".into()));
    }
    let mut heights = BTreeMap::new();
    let mut path = BTreeSet::new();
    for role in roles.values() {
        visit(role, roles, &mut path, &mut heights, 1)?;
    }
    Ok(heights)
}

fn balanced_or(mut expressions: Vec<Expr>) -> Option<Expr> {
    while expressions.len() > 1 {
        let mut next = Vec::with_capacity(expressions.len().div_ceil(2));
        let mut pending = expressions.into_iter();
        while let Some(left) = pending.next() {
            next.push(match pending.next() {
                Some(right) => Expr::Binary {
                    left: Box::new(left),
                    op: BinaryOp::Or,
                    right: Box::new(right),
                },
                None => left,
            });
        }
        expressions = next;
    }
    expressions.pop()
}

impl Transaction {
    pub(super) fn access_for(
        &self,
        principal: &str,
        tenant: &str,
        resource: &str,
    ) -> Result<EffectiveAccess> {
        self.check_epoch()?;
        let direct = self
            .working
            .grants
            .get(&scope(principal, tenant))
            .and_then(|g| g.get(resource));
        let mut names = BTreeSet::new();
        let mut candidates = Vec::new();
        if let Some(policy) = direct {
            candidates.push(policy.clone());
        } else {
            let mut pending: Vec<_> = self
                .working
                .memberships
                .get(&scope(principal, tenant))
                .into_iter()
                .flatten()
                .map(|name| (name.clone(), 1))
                .collect();
            while let Some((name, depth)) = pending.pop() {
                if depth > 16 {
                    return Err(Error::ResourceLimit("role inheritance depth 16".into()));
                }
                if !names.insert(name.clone()) {
                    continue;
                }
                let role = self
                    .working
                    .roles
                    .get(&scope(&name, tenant))
                    .ok_or(Error::Corruption)?;
                if let Some(policy) = role.grants.get(resource) {
                    candidates.push(policy.clone());
                }
                pending.extend(role.parents.iter().map(|name| (name.clone(), depth + 1)));
            }
        }
        let mut denied_fields = BTreeSet::new();
        let mut denied_paths: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for policy in &candidates {
            denied_fields.extend(policy.denied_fields.iter().cloned());
            for (field, paths) in &policy.denied_paths {
                denied_paths
                    .entry(field.clone())
                    .or_default()
                    .extend(paths.iter().cloned());
            }
        }
        for paths in denied_paths.values_mut() {
            paths.sort();
            paths.dedup();
        }
        Ok(EffectiveAccess {
            source: if direct.is_some() { "direct" } else { "roles" }.into(),
            roles: names.into_iter().collect(),
            candidates,
            denied_fields,
            denied_paths,
        })
    }
    pub fn effective_access(
        &self,
        principal: &str,
        tenant: &str,
        resource: &str,
    ) -> Result<EffectiveAccess> {
        self.require_management()?;
        self.access_for(principal, tenant, resource)
    }
    pub(super) fn effective_policy(&self, table: &str, write: bool) -> Result<AccessPolicy> {
        let access = self.access_for(&self.session.principal, &self.session.tenant, table)?;
        let policies: Vec<_> = access
            .candidates
            .iter()
            .filter(|p| if write { p.write } else { p.read })
            .collect();
        if policies.is_empty() {
            return Err(Error::Denied);
        }
        let using = if policies.iter().any(|p| p.using.is_none()) {
            None
        } else {
            balanced_or(policies.iter().filter_map(|p| p.using.clone()).collect())
        };
        Ok(AccessPolicy {
            read: !write,
            write,
            using,
            denied_fields: access.denied_fields,
            denied_paths: access.denied_paths,
            // Per-grant checks and probe authority are selected together at the final mutation boundary.
            constraint_probe: policies.iter().all(|p| p.constraint_probe),
            ..Default::default()
        })
    }
    pub(super) fn write_policies(
        &mut self,
        table: &str,
        old: Option<&StoredRow>,
        new: Option<&LabeledRow>,
    ) -> Result<Vec<AccessPolicy>> {
        if self.session.admin {
            return Ok(vec![AccessPolicy {
                read: true,
                write: true,
                constraint_probe: true,
                ..Default::default()
            }]);
        }
        let access = self.access_for(&self.session.principal, &self.session.tenant, table)?;
        let provenance = self.table(table)?.storage.provenance();
        let mut allowed = Vec::new();
        for mut policy in access.candidates.into_iter().filter(|p| p.write) {
            self.charge(1)?;
            if let (Some(old), Some(using)) = (old, &policy.using) {
                let mut row = LabeledRow::input(old.row.as_ref().clone());
                row.provenance = provenance;
                for field in row.fields.values_mut() {
                    *field = field.clone().with_provenance(provenance);
                }
                let result = self.evaluate(using, &row, &[])?;
                self.observe_control(result.provenance());
                if !result.value().as_bool()? {
                    continue;
                }
            }
            if let (Some(new), Some(check)) = (new, &policy.check) {
                let result = self.evaluate(check, new, &[])?;
                self.observe_control(result.provenance());
                if !result.value().as_bool()? {
                    continue;
                }
            }
            policy.denied_fields = access.denied_fields.clone();
            policy.denied_paths = access.denied_paths.clone();
            allowed.push(policy);
        }
        if allowed.is_empty() {
            Err(Error::Denied)
        } else {
            Ok(allowed)
        }
    }
    pub(super) fn export_authorized(&self, source: &str) -> Result<bool> {
        Ok(self
            .access_for(&self.session.principal, &self.session.tenant, source)?
            .candidates
            .iter()
            .any(|p| p.export_volatile && (p.read || self.session.admin)))
    }
    pub(super) fn export_rows(&mut self, source: &str) -> Result<Vec<LabeledRow>> {
        let grants: Vec<_> = self
            .access_for(&self.session.principal, &self.session.tenant, source)?
            .candidates
            .into_iter()
            .filter(|p| p.export_volatile && (p.read || self.session.admin))
            .collect();
        if grants.is_empty() {
            return Err(Error::Denied);
        }
        let candidates = self.scan(source)?.rows;
        let mut rows = Vec::new();
        for row in candidates {
            self.charge(1)?;
            let mut allowed = false;
            for grant in &grants {
                self.charge(1)?;
                allowed = match &grant.using {
                    None => true,
                    Some(using) => self.evaluate(using, &row, &[])?.value().as_bool()?,
                };
                if allowed {
                    break;
                }
            }
            if allowed {
                rows.push(row);
            }
        }
        Ok(rows)
    }
    pub fn change_role(&mut self, change: RoleChange) -> Result<()> {
        self.statement(|tx| {
            tx.require_management()?;
            tx.durable_effect(Provenance::Durable, StoragePolicy::Durable)?;
            match change {
                RoleChange::Save(role) => {
                    if !valid_name(&role.name)
                        || role.tenant.is_empty()
                        || role.tenant.len() > 256
                        || role.parents.len() > 128
                    {
                        return Err(Error::Validation("role name, tenant, or parents".into()));
                    }
                    for (resource, policy) in &role.grants {
                        tx.validate_grant(resource, policy)?;
                    }
                    tx.working
                        .roles
                        .insert(scope(&role.name, &role.tenant), role);
                    check_roles(&tx.working.roles)?;
                }
                RoleChange::Remove { tenant, name } => {
                    if tx
                        .working
                        .roles
                        .values()
                        .any(|r| r.tenant == tenant && r.parents.contains(&name))
                        || tx.working.memberships.iter().any(|(id, roles)| {
                            roles.contains(&name)
                                && decode_scope(id).is_ok_and(|(_, t)| t == tenant)
                        })
                    {
                        return Err(Error::Constraint);
                    }
                    tx.working
                        .roles
                        .remove(&scope(&name, &tenant))
                        .ok_or(Error::NotFound)?;
                }
                RoleChange::Membership(membership) => {
                    if membership.principal.is_empty()
                        || membership.principal.len() > 256
                        || membership.tenant.is_empty()
                        || membership.tenant.len() > 256
                        || membership.roles.len() > 256
                    {
                        return Err(Error::Validation(
                            "membership principal, tenant, or roles".into(),
                        ));
                    }
                    for role in &membership.roles {
                        if !tx
                            .working
                            .roles
                            .contains_key(&scope(role, &membership.tenant))
                        {
                            return Err(Error::Validation(
                                "role must exist in the same tenant".into(),
                            ));
                        }
                    }
                    tx.working.memberships.insert(
                        scope(&membership.principal, &membership.tenant),
                        membership.roles,
                    );
                }
            }
            tx.security = true;
            Ok(())
        })
    }
    pub(super) fn validate_grant(&self, resource: &str, policy: &AccessPolicy) -> Result<()> {
        if let Some(routine) = resource.strip_prefix("@routine:") {
            self.routine(routine)?;
        } else {
            self.table(resource)?;
            if policy.write && (policy.using.is_some() || !policy.read) && !policy.constraint_probe
            {
                return Err(Error::Validation(
                    "filtered write grants require explicit constraint_probe permission".into(),
                ));
            }
            for paths in policy.denied_paths.values() {
                for path in paths {
                    crate::json_path(&serde_json::Value::Null, path)?;
                }
            }
        }
        Ok(())
    }
    pub fn check_policy(&mut self, check: PolicyCheck) -> Result<PolicyDecision> {
        self.require_management()?;
        let access = self.access_for(&check.principal, &check.tenant, &check.resource)?;
        let mut allowed = false;
        for p in &access.candidates {
            if !(if check.write { p.write } else { p.read }) {
                continue;
            }
            let using = if let (Some(expr), Some(row)) = (&p.using, &check.old) {
                self.evaluate(expr, &LabeledRow::input(row.clone()), &[])?
                    .value()
                    .as_bool()?
            } else {
                p.using.is_none() || check.old.is_none() && check.write
            };
            let checked = if let (Some(expr), Some(row)) = (&p.check, &check.new) {
                self.evaluate(expr, &LabeledRow::input(row.clone()), &[])?
                    .value()
                    .as_bool()?
            } else {
                p.check.is_none() || !check.write
            };
            allowed |= using && checked;
        }
        Ok(PolicyDecision { allowed, access })
    }
}

impl Transaction {
    pub(super) fn mutation_policy(
        &mut self,
        table: &Table,
        old: Option<&StoredRow>,
        new: Option<&LabeledRow>,
    ) -> Result<AccessPolicy> {
        for policy in self.write_policies(&table.name, old, new)? {
            let mut permitted = true;
            if new.is_some() {
                for fk in &table.foreign_keys {
                    if self
                        .require_probe(&policy, &fk.parent_table, &fk.parent_columns)
                        .is_err()
                    {
                        permitted = false;
                        break;
                    }
                }
                if let Some(edge) = &table.edge {
                    for parent in [&edge.from_table, &edge.to_table] {
                        let t = self.table(parent)?;
                        if self.require_probe(&policy, parent, &t.primary_key).is_err() {
                            permitted = false;
                            break;
                        }
                    }
                }
            } else {
                for child in self.working.tables.values() {
                    for fk in &child.foreign_keys {
                        if fk.parent_table == table.name
                            && self
                                .require_probe(&policy, &child.name, &fk.columns)
                                .is_err()
                        {
                            permitted = false;
                        }
                    }
                    if let Some(edge) = &child.edge {
                        for (parent, columns) in [
                            (&edge.from_table, &edge.from_columns),
                            (&edge.to_table, &edge.to_columns),
                        ] {
                            if parent == &table.name
                                && self.require_probe(&policy, &child.name, columns).is_err()
                            {
                                permitted = false;
                            }
                        }
                    }
                }
            }
            if permitted {
                return Ok(policy);
            }
        }
        Err(Error::Denied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(name: &str, parents: BTreeSet<String>) -> Role {
        Role {
            tenant: "team".into(),
            name: name.into(),
            parents,
            grants: BTreeMap::new(),
        }
    }

    #[test]
    fn converging_role_diamonds_are_memoized_and_longest_paths_still_bounded() {
        let mut roles = BTreeMap::new();
        let mut parents = BTreeSet::new();
        for level in 0..16 {
            let mut current = BTreeSet::new();
            for branch in 0..8 {
                let name = format!("level_{level:02}_{branch}");
                roles.insert(scope(&name, "team"), role(&name, parents.clone()));
                current.insert(name);
            }
            parents = current;
        }
        let heights = role_heights(&roles).unwrap();
        assert_eq!(heights.len(), 128);
        for branch in 0..8 {
            assert_eq!(heights[&scope(&format!("level_15_{branch}"), "team")], 16);
        }
        roles.insert(scope("overflow", "team"), role("overflow", parents));
        assert!(matches!(check_roles(&roles), Err(Error::ResourceLimit(_))));
    }

    #[test]
    fn memoized_role_validation_retains_cycle_and_tenant_checks() {
        let mut roles = BTreeMap::from([
            (scope("a", "team"), role("a", BTreeSet::from(["b".into()]))),
            (scope("b", "team"), role("b", BTreeSet::from(["a".into()]))),
        ]);
        assert!(matches!(check_roles(&roles), Err(Error::Validation(_))));
        roles.get_mut(&scope("b", "team")).unwrap().parents.clear();
        assert!(check_roles(&roles).is_ok());
        let mut foreign = role("b", BTreeSet::new());
        foreign.tenant = "other".into();
        roles.remove(&scope("b", "team"));
        roles.insert(scope("b", "other"), foreign);
        assert!(matches!(check_roles(&roles), Err(Error::Validation(_))));
    }

    #[test]
    fn ten_thousand_predicates_form_a_balanced_or_without_reordering_leaves() {
        fn inspect(expr: &Expr, leaves: &mut Vec<i64>) -> usize {
            match expr {
                Expr::Binary {
                    left,
                    op: BinaryOp::Or,
                    right,
                } => {
                    let a = inspect(left, leaves);
                    let b = inspect(right, leaves);
                    1 + a.max(b)
                }
                Expr::Literal(Value::Int(value)) => {
                    leaves.push(*value);
                    1
                }
                _ => panic!("unexpected generated predicate"),
            }
        }
        assert!(balanced_or(vec![]).is_none());
        for count in [1, 2, 3, 15, 10_000] {
            let tree =
                balanced_or((0..count).map(|i| Expr::Literal(Value::Int(i))).collect()).unwrap();
            let mut leaves = Vec::new();
            let depth = inspect(&tree, &mut leaves);
            assert!(
                depth <= 15,
                "balanced depth for {count} predicates was {depth}"
            );
            assert_eq!(leaves, (0..count).collect::<Vec<_>>());
        }
    }

    fn records() -> Table {
        Table::new(
            "records",
            vec![Column {
                name: "id".into(),
                data_type: DataType::Int,
                nullable: false,
            }],
            vec!["id".into()],
            StoragePolicy::MemoryOnly,
        )
    }

    #[test]
    fn every_write_candidate_consumes_execution_budget_even_without_predicates() {
        let db = Database::memory().unwrap();
        let admin = db.admin_session("team");
        let mut tx = db.begin(&admin).unwrap();
        tx.create_table(records()).unwrap();
        for name in ["a", "b"] {
            let mut role = role(name, BTreeSet::new());
            role.grants.insert(
                "records".into(),
                AccessPolicy {
                    read: true,
                    write: true,
                    ..Default::default()
                },
            );
            tx.change_role(RoleChange::Save(role)).unwrap();
        }
        tx.change_role(RoleChange::Membership(Membership {
            tenant: "team".into(),
            principal: "writer".into(),
            roles: BTreeSet::from(["a".into(), "b".into()]),
        }))
        .unwrap();
        tx.commit("role-fixture").unwrap();
        let mut tx = db.begin(&db.session("writer", "team")).unwrap();
        tx.work = 9_999_999;
        let row = LabeledRow::input(BTreeMap::from([("id".into(), Value::Int(1))]));
        assert!(matches!(
            tx.write_policies("records", None, Some(&row)),
            Err(Error::ResourceLimit(_))
        ));
        assert_eq!(tx.work, 10_000_001);
    }

    #[test]
    fn export_filters_charge_each_row_and_candidate_without_predicates() {
        let db = Database::memory().unwrap();
        let admin = db.admin_session("team");
        let mut tx = db.begin(&admin).unwrap();
        tx.create_table(records()).unwrap();
        tx.grant(
            "reader",
            "team",
            "records",
            AccessPolicy {
                read: true,
                export_volatile: true,
                ..Default::default()
            },
        )
        .unwrap();
        tx.commit("grant-fixture").unwrap();
        let mut tx = db.begin(&admin).unwrap();
        tx.insert("records", BTreeMap::from([("id".into(), Value::Int(1))]))
            .unwrap();
        tx.commit("memory-fixture").unwrap();
        let reader = db.session("reader", "team");
        let mut scan = db.begin(&reader).unwrap();
        scan.scan("records").unwrap();
        let mut export = db.begin(&reader).unwrap();
        assert_eq!(export.export_rows("records").unwrap().len(), 1);
        assert_eq!(export.work, scan.work + 2);
    }
}
