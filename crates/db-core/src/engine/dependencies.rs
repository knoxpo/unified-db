//! Structural catalog dependencies. Row values and ordinary literals are never renamed.
use crate::*;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

struct Budget(usize);
impl Budget {
    fn visit(&mut self, depth: usize) -> Result<()> {
        self.0 += 1;
        if depth > 64 || self.0 > 1_000_000 {
            Err(Error::ResourceLimit("migration dependency work".into()))
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
struct Bindings {
    tables: BTreeMap<String, BTreeSet<String>>,
    locals: BTreeSet<String>,
}

fn collect_bindings(
    ops: &[Instruction],
    bindings: &mut Bindings,
    budget: &mut Budget,
    depth: usize,
) -> Result<()> {
    for op in ops {
        budget.visit(depth)?;
        match op {
            Instruction::ForEach {
                table,
                binding,
                body,
            } => {
                bindings
                    .tables
                    .entry(binding.clone())
                    .or_default()
                    .insert(table.clone());
                collect_bindings(body, bindings, budget, depth + 1)?;
            }
            Instruction::Let { name, .. } => {
                bindings.locals.insert(name.clone());
            }
            Instruction::If {
                then_body,
                else_body,
                ..
            } => {
                collect_bindings(then_body, bindings, budget, depth + 1)?;
                collect_bindings(else_body, bindings, budget, depth + 1)?;
            }
            Instruction::TryCatch { body, handler } => {
                collect_bindings(body, bindings, budget, depth + 1)?;
                collect_bindings(handler, bindings, budget, depth + 1)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn expression_calls(
    expr: &Expr,
    calls: &mut BTreeSet<String>,
    budget: &mut Budget,
    depth: usize,
) -> Result<()> {
    budget.visit(depth)?;
    match expr {
        Expr::Call { name, args } => {
            calls.insert(name.clone());
            for arg in args {
                expression_calls(arg, calls, budget, depth + 1)?;
            }
        }
        Expr::Binary { left, right, .. } => {
            expression_calls(left, calls, budget, depth + 1)?;
            expression_calls(right, calls, budget, depth + 1)?;
        }
        Expr::Not(expr) | Expr::IsNull(expr) => expression_calls(expr, calls, budget, depth + 1)?,
        _ => {}
    }
    Ok(())
}

fn routine_calls(
    ops: &[Instruction],
    calls: &mut BTreeSet<String>,
    budget: &mut Budget,
    depth: usize,
) -> Result<()> {
    for op in ops {
        budget.visit(depth)?;
        match op {
            Instruction::Let { value, .. }
            | Instruction::SetNew { value, .. }
            | Instruction::Return(value) => expression_calls(value, calls, budget, depth + 1)?,
            Instruction::If {
                condition,
                then_body,
                else_body,
            } => {
                expression_calls(condition, calls, budget, depth + 1)?;
                routine_calls(then_body, calls, budget, depth + 1)?;
                routine_calls(else_body, calls, budget, depth + 1)?;
            }
            Instruction::TryCatch { body, handler } => {
                routine_calls(body, calls, budget, depth + 1)?;
                routine_calls(handler, calls, budget, depth + 1)?;
            }
            Instruction::ForEach { body, .. } => routine_calls(body, calls, budget, depth + 1)?,
            Instruction::Insert { fields, .. } | Instruction::Put { fields, .. } => {
                for expr in fields.values() {
                    expression_calls(expr, calls, budget, depth + 1)?;
                }
            }
            Instruction::Delete { key, .. } => {
                for expr in key {
                    expression_calls(expr, calls, budget, depth + 1)?;
                }
            }
            Instruction::Call { routine, args } => {
                calls.insert(routine.clone());
                for expr in args {
                    expression_calls(expr, calls, budget, depth + 1)?;
                }
            }
            Instruction::Raise => {}
        }
    }
    Ok(())
}

fn call_graph(
    catalog: &AdminCatalog,
    budget: &mut Budget,
) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let names: BTreeSet<_> = catalog
        .routines
        .iter()
        .map(|routine| routine.name.as_str())
        .collect();
    catalog
        .routines
        .iter()
        .map(|routine| {
            let mut calls = BTreeSet::new();
            routine_calls(&routine.body, &mut calls, budget, 0)?;
            let calls = calls
                .into_iter()
                .filter_map(|name| {
                    if names.contains(name.as_str()) {
                        Some(name)
                    } else {
                        let lower = name.to_ascii_lowercase();
                        names.contains(lower.as_str()).then_some(lower)
                    }
                })
                .collect();
            Ok((routine.name.clone(), calls))
        })
        .collect()
}

pub(super) fn called_routines(body: &[Instruction]) -> Result<BTreeSet<String>> {
    let mut calls = BTreeSet::new();
    routine_calls(body, &mut calls, &mut Budget(0), 0)?;
    Ok(calls
        .into_iter()
        .map(|name| name.to_ascii_lowercase())
        .collect())
}

pub(super) fn expression_routines(expr: &Expr) -> Result<BTreeSet<String>> {
    let mut calls = BTreeSet::new();
    expression_calls(expr, &mut calls, &mut Budget(0), 0)?;
    Ok(calls
        .into_iter()
        .map(|name| name.to_ascii_lowercase())
        .collect())
}

fn trigger_contexts(
    catalog: &AdminCatalog,
    calls: &BTreeMap<String, BTreeSet<String>>,
    budget: &mut Budget,
) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let mut contexts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut queue: VecDeque<_> = catalog
        .triggers
        .iter()
        .map(|trigger| (trigger.routine.clone(), trigger.table.clone()))
        .collect();
    while let Some((routine, table)) = queue.pop_front() {
        budget.visit(0)?;
        if !contexts
            .entry(routine.clone())
            .or_default()
            .insert(table.clone())
        {
            continue;
        }
        if let Some(children) = calls.get(&routine) {
            queue.extend(children.iter().map(|child| (child.clone(), table.clone())));
        }
    }
    Ok(contexts)
}

struct Walk<'a> {
    catalog: &'a AdminCatalog,
    table: &'a str,
    column: Option<&'a str>,
    replacement: Option<&'a str>,
}
impl Walk<'_> {
    fn name(&self, name: &mut String, table_name: bool) -> bool {
        let matches = if table_name {
            self.column.is_none() && name == self.table
        } else {
            self.column.is_some_and(|column| name == column)
        };
        if matches && let Some(replacement) = self.replacement {
            *name = replacement.into();
        }
        matches
    }
    fn names(&self, names: &mut [String]) -> bool {
        names
            .iter_mut()
            .fold(false, |found, name| self.name(name, false) || found)
    }
    fn column_name(
        &self,
        name: &mut String,
        row_table: Option<&str>,
        bindings: &Bindings,
        contexts: &BTreeSet<String>,
    ) -> Result<bool> {
        let Some(column) = self.column else {
            return Ok(false);
        };
        if row_table == Some(self.table) && name == column {
            return Ok(self.name(name, false));
        }
        let Some((binding, field)) = name.rsplit_once('.') else {
            return Ok(false);
        };
        if field != column {
            return Ok(false);
        }
        let targets = if binding == "OLD" || binding == "NEW" {
            Some(contexts)
        } else {
            bindings.tables.get(binding)
        };
        let Some(targets) = targets.filter(|tables| tables.contains(self.table)) else {
            return Ok(false);
        };
        if targets.len() != 1
            || bindings.locals.contains(name)
            || ((binding == "OLD" || binding == "NEW") && bindings.tables.contains_key(binding))
        {
            return Err(Error::Unsupported(
                "ambiguous routine binding or shared trigger dependency".into(),
            ));
        }
        if let Some(replacement) = self.replacement {
            *name = format!("{binding}.{replacement}");
        }
        Ok(true)
    }
    fn expression(
        &self,
        expr: &mut Expr,
        row_table: Option<&str>,
        bindings: &Bindings,
        contexts: &BTreeSet<String>,
        budget: &mut Budget,
        depth: usize,
    ) -> Result<bool> {
        budget.visit(depth)?;
        match expr {
            Expr::Column(name) => self.column_name(name, row_table, bindings, contexts),
            Expr::Binary { left, right, .. } => {
                let a = self.expression(left, row_table, bindings, contexts, budget, depth + 1)?;
                let b = self.expression(right, row_table, bindings, contexts, budget, depth + 1)?;
                Ok(a || b)
            }
            Expr::Not(expr) | Expr::IsNull(expr) => {
                self.expression(expr, row_table, bindings, contexts, budget, depth + 1)
            }
            Expr::Call { name, args } => {
                let function = name.to_ascii_uppercase();
                let resource_call = matches!(
                    function.as_str(),
                    "SEARCH_MATCH" | "SEARCH_SCORE" | "GRAPH_EXISTS"
                );
                let mut found = false;
                if resource_call {
                    let Some(Expr::Literal(Value::Text(resource))) = args.first() else {
                        return Err(Error::Unsupported(
                            "dynamic resource references prevent safe schema migration".into(),
                        ));
                    };
                    if resource == self.table {
                        found = self.column.is_none();
                        if let Some(column) = self.column
                            && function.starts_with("SEARCH_")
                        {
                            let Some(Expr::Literal(Value::Text(index))) = args.get(1) else {
                                return Err(Error::Unsupported(
                                    "dynamic search index prevents safe schema migration".into(),
                                ));
                            };
                            let indexed = self
                                .catalog
                                .tables
                                .iter()
                                .find(|table| table.name == self.table)
                                .and_then(|table| {
                                    table.search.iter().find(|search| &search.name == index)
                                })
                                .is_some_and(|search| search.fields.contains_key(column));
                            if indexed {
                                // Dropping the field also drops the dependent index. The caller
                                // must therefore be included in the dependency closure.
                                found = true;
                                let Some(Expr::Literal(Value::Text(query))) = args.get(3) else {
                                    return Err(Error::Unsupported("dynamic field-scoped search requires an explicit routine replacement".into()));
                                };
                                if query
                                    .split(|c: char| {
                                        !c.is_ascii_alphanumeric() && c != '_' && c != ':'
                                    })
                                    .any(|part| part.starts_with(&format!("{column}:")))
                                {
                                    return Err(Error::Unsupported("field-scoped search requires an explicit routine replacement".into()));
                                }
                            }
                        }
                        if self.column.is_none()
                            && let Some(replacement) = self.replacement
                        {
                            args[0] = Expr::Literal(Value::Text(replacement.into()));
                        }
                    }
                }
                for expr in args {
                    found |=
                        self.expression(expr, row_table, bindings, contexts, budget, depth + 1)?;
                }
                Ok(found)
            }
            Expr::Literal(_) | Expr::Param(_) => Ok(false),
        }
    }
    fn policy(
        &self,
        policy: &mut AccessPolicy,
        resource: &str,
        budget: &mut Budget,
    ) -> Result<bool> {
        let mut found = false;
        if resource == self.table
            && let Some(column) = self.column
        {
            if policy.denied_fields.contains(column) {
                found = true;
                if let Some(replacement) = self.replacement {
                    policy.denied_fields.remove(column);
                    policy.denied_fields.insert(replacement.into());
                }
            }
            if policy.denied_paths.contains_key(column) {
                found = true;
                if let Some(replacement) = self.replacement {
                    if policy.denied_paths.contains_key(replacement) {
                        return Err(Error::Constraint);
                    }
                    let paths = policy
                        .denied_paths
                        .remove(column)
                        .expect("existing policy path");
                    policy.denied_paths.insert(replacement.into(), paths);
                }
            }
        }
        for expr in [&mut policy.using, &mut policy.check].into_iter().flatten() {
            found |= self.expression(
                expr,
                Some(resource),
                &Bindings::default(),
                &BTreeSet::new(),
                budget,
                0,
            )?;
        }
        Ok(found || (self.column.is_none() && resource == self.table))
    }
    fn routine(
        &self,
        routine: &mut Routine,
        contexts: &BTreeSet<String>,
        budget: &mut Budget,
    ) -> Result<bool> {
        let mut bindings = Bindings::default();
        bindings.locals.extend(routine.params.iter().cloned());
        collect_bindings(&routine.body, &mut bindings, budget, 0)?;
        self.instructions(&mut routine.body, &bindings, contexts, budget, 0)
    }
    fn instructions(
        &self,
        ops: &mut [Instruction],
        bindings: &Bindings,
        contexts: &BTreeSet<String>,
        budget: &mut Budget,
        depth: usize,
    ) -> Result<bool> {
        let mut found = false;
        for op in ops {
            budget.visit(depth)?;
            match op {
                Instruction::Let { value, .. } | Instruction::Return(value) => {
                    found |= self.expression(value, None, bindings, contexts, budget, depth + 1)?
                }
                Instruction::SetNew { field, value } => {
                    if contexts.contains(self.table)
                        && self.column.is_some_and(|column| field == column)
                    {
                        if contexts.len() > 1 {
                            return Err(Error::Unsupported(
                                "shared trigger routine requires explicit replacement".into(),
                            ));
                        }
                        found |= self.name(field, false);
                    }
                    found |= self.expression(value, None, bindings, contexts, budget, depth + 1)?;
                }
                Instruction::If {
                    condition,
                    then_body,
                    else_body,
                } => {
                    found |=
                        self.expression(condition, None, bindings, contexts, budget, depth + 1)?;
                    found |= self.instructions(then_body, bindings, contexts, budget, depth + 1)?;
                    found |= self.instructions(else_body, bindings, contexts, budget, depth + 1)?;
                }
                Instruction::TryCatch { body, handler } => {
                    found |= self.instructions(body, bindings, contexts, budget, depth + 1)?;
                    found |= self.instructions(handler, bindings, contexts, budget, depth + 1)?;
                }
                Instruction::ForEach { table, body, .. } => {
                    found |= self.name(table, true);
                    found |= self.instructions(body, bindings, contexts, budget, depth + 1)?;
                }
                Instruction::Insert { table, fields } | Instruction::Put { table, fields } => {
                    let target = table == self.table;
                    found |= self.name(table, true);
                    if target && self.column.is_some() {
                        // Native row replacement maps depend on the entire schema, including absent fields.
                        found = true;
                        if let (Some(column), Some(replacement)) = (self.column, self.replacement)
                            && let Some(value) = fields.remove(column)
                        {
                            if fields.contains_key(replacement) {
                                return Err(Error::Constraint);
                            }
                            fields.insert(replacement.into(), value);
                        }
                    }
                    for expr in fields.values_mut() {
                        found |=
                            self.expression(expr, None, bindings, contexts, budget, depth + 1)?;
                    }
                }
                Instruction::Delete { table, key } => {
                    let key_dependency = table == self.table
                        && self.column.is_some_and(|column| {
                            self.catalog
                                .tables
                                .iter()
                                .find(|t| &t.name == table)
                                .is_some_and(|t| t.primary_key.iter().any(|key| key == column))
                        });
                    found |= self.name(table, true) || key_dependency;
                    for expr in key {
                        found |=
                            self.expression(expr, None, bindings, contexts, budget, depth + 1)?;
                    }
                }
                Instruction::Call { args, .. } => {
                    for expr in args {
                        found |=
                            self.expression(expr, None, bindings, contexts, budget, depth + 1)?;
                    }
                }
                Instruction::Raise => {}
            }
        }
        Ok(found)
    }
}

fn walk_catalog(
    catalog: &mut AdminCatalog,
    original: &AdminCatalog,
    table: &str,
    column: Option<&str>,
    replacement: Option<&str>,
) -> Result<Vec<String>> {
    let target = original
        .tables
        .iter()
        .find(|candidate| candidate.name == table)
        .ok_or(Error::NotFound)?;
    if column.is_some_and(|column| !target.columns.iter().any(|field| field.name == column)) {
        return Err(Error::NotFound);
    }
    let walk = Walk {
        catalog: original,
        table,
        column,
        replacement,
    };
    let mut budget = Budget(0);
    let calls = call_graph(original, &mut budget)?;
    let contexts = trigger_contexts(original, &calls, &mut budget)?;
    let mut affected = BTreeSet::new();
    for descriptor in &mut catalog.tables {
        let own = descriptor.name == table;
        let mut changed = false;
        if own && let Some(column) = column {
            for field in &mut descriptor.columns {
                if field.name == column
                    && let Some(replacement) = replacement
                {
                    field.name = replacement.into();
                }
            }
            changed |= walk.names(&mut descriptor.primary_key);
            for unique in &mut descriptor.unique {
                changed |= walk.names(unique);
            }
            if descriptor.hidden_fields.contains(column)
                && let Some(replacement) = replacement
            {
                descriptor.hidden_fields.remove(column);
                descriptor.hidden_fields.insert(replacement.into());
            }
        }
        for foreign in &mut descriptor.foreign_keys {
            if own && column.is_some() {
                changed |= walk.names(&mut foreign.columns);
            }
            if foreign.parent_table == table {
                if column.is_some() {
                    changed |= walk.names(&mut foreign.parent_columns);
                } else {
                    changed |= walk.name(&mut foreign.parent_table, true);
                }
            }
        }
        if let Some(edge) = &mut descriptor.edge {
            if own && column.is_some() {
                changed |= walk.names(&mut edge.from_columns);
                changed |= walk.names(&mut edge.to_columns);
            }
            for endpoint in [&mut edge.from_table, &mut edge.to_table] {
                if endpoint == table {
                    if column.is_none() {
                        changed |= walk.name(endpoint, true);
                    } else if column
                        .is_some_and(|column| target.primary_key.iter().any(|key| key == column))
                    {
                        changed = true;
                    }
                }
            }
        }
        for index in &mut descriptor.indexes {
            if own && (column.is_none() || walk.names(&mut index.columns)) {
                affected.insert(format!("index:{table}:{}", index.name));
            }
        }
        for index in &mut descriptor.json_indexes {
            if own && (column.is_none() || walk.name(&mut index.field, false)) {
                affected.insert(format!("index:{table}:{}", index.name));
            }
        }
        for index in &mut descriptor.search {
            if own && let Some(column) = column {
                // A column a setting names is a dependency exactly like an indexed field.
                if index.settings.rename_column(column, replacement) {
                    affected.insert(format!("index:{table}:{}", index.name));
                }
                if index.fields.contains_key(column) {
                    affected.insert(format!("index:{table}:{}", index.name));
                    if let Some(replacement) = replacement {
                        let weight = index.fields.remove(column).expect("existing search field");
                        if index.fields.insert(replacement.into(), weight).is_some() {
                            return Err(Error::Constraint);
                        }
                    }
                }
            } else if own {
                affected.insert(format!("index:{table}:{}", index.name));
            }
        }
        let row_table = descriptor.name.clone();
        for expression in &mut descriptor.checks {
            changed |= walk.expression(
                expression,
                Some(&row_table),
                &Bindings::default(),
                &BTreeSet::new(),
                &mut budget,
                0,
            )?;
        }
        if changed {
            affected.insert(format!("table:{}", descriptor.name));
        }
        if own
            && column.is_none()
            && let Some(replacement) = replacement
        {
            descriptor.name = replacement.into();
        }
    }
    let mut routines = BTreeSet::new();
    for routine in &mut catalog.routines {
        if walk.routine(
            routine,
            contexts.get(&routine.name).unwrap_or(&BTreeSet::new()),
            &mut budget,
        )? {
            routines.insert(routine.name.clone());
        }
    }
    let mut callers: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (caller, callees) in &calls {
        for callee in callees {
            callers.entry(callee).or_default().push(caller);
        }
    }
    let mut queue: VecDeque<_> = routines.iter().cloned().collect();
    while let Some(callee) = queue.pop_front() {
        budget.visit(0)?;
        for caller in callers.get(callee.as_str()).into_iter().flatten() {
            if routines.insert((*caller).into()) {
                queue.push_back((*caller).into());
            }
        }
    }
    for routine in &routines {
        affected.insert(format!("routine:{routine}"));
    }
    for descriptor in &catalog.tables {
        for expression in &descriptor.checks {
            if broken_expression(expression, &routines, &BTreeSet::new(), &mut budget, 0)? {
                affected.insert(format!("table:{}", descriptor.name));
            }
        }
    }
    for trigger in &mut catalog.triggers {
        if (column.is_none() && trigger.table == table) || routines.contains(&trigger.routine) {
            affected.insert(format!("trigger:{}", trigger.name));
        }
        walk.name(&mut trigger.table, true);
    }
    for grant in &mut catalog.grants {
        let changed = walk.policy(&mut grant.policy, &grant.resource, &mut budget)?
            || broken_policy(&grant.policy, &routines, &BTreeSet::new(), &mut budget)?
            || grant
                .resource
                .strip_prefix("@routine:")
                .is_some_and(|routine| routines.contains(routine));
        if changed {
            affected.insert(format!(
                "grant:{}:{}:{}",
                grant.principal, grant.tenant, grant.resource
            ));
        }
        walk.name(&mut grant.resource, true);
    }
    for role in &mut catalog.roles {
        let mut changed = false;
        for (resource, policy) in &mut role.grants {
            changed |= walk.policy(policy, resource, &mut budget)?
                || broken_policy(policy, &routines, &BTreeSet::new(), &mut budget)?
                || resource
                    .strip_prefix("@routine:")
                    .is_some_and(|routine| routines.contains(routine));
        }
        if column.is_none()
            && let Some(replacement) = replacement
            && let Some(policy) = role.grants.remove(table)
            && role.grants.insert(replacement.into(), policy).is_some()
        {
            return Err(Error::Constraint);
        }
        if changed {
            affected.insert(format!("role:{}:{}", role.tenant, role.name));
        }
    }
    Ok(affected.into_iter().collect())
}

fn broken_expression(
    expr: &Expr,
    routines: &BTreeSet<String>,
    graph: &BTreeSet<String>,
    budget: &mut Budget,
    depth: usize,
) -> Result<bool> {
    budget.visit(depth)?;
    match expr {
        Expr::Call { name, args } => {
            let mut broken =
                routines.contains(name) || routines.contains(&name.to_ascii_lowercase());
            if name.eq_ignore_ascii_case("GRAPH_EXISTS") && !graph.is_empty() {
                let Some(Expr::Literal(Value::Text(resource))) = args.first() else {
                    return Err(Error::Unsupported(
                        "dynamic graph resource prevents safe cascading migration".into(),
                    ));
                };
                broken |= graph.contains(resource);
            }
            for arg in args {
                broken |= broken_expression(arg, routines, graph, budget, depth + 1)?;
            }
            Ok(broken)
        }
        Expr::Binary { left, right, .. } => {
            Ok(broken_expression(left, routines, graph, budget, depth + 1)?
                | broken_expression(right, routines, graph, budget, depth + 1)?)
        }
        Expr::Not(expr) | Expr::IsNull(expr) => {
            broken_expression(expr, routines, graph, budget, depth + 1)
        }
        _ => Ok(false),
    }
}
fn broken_policy(
    policy: &AccessPolicy,
    routines: &BTreeSet<String>,
    graph: &BTreeSet<String>,
    budget: &mut Budget,
) -> Result<bool> {
    let mut broken = false;
    for expr in [&policy.using, &policy.check].into_iter().flatten() {
        broken |= broken_expression(expr, routines, graph, budget, 0)?;
    }
    Ok(broken)
}
fn graph_consumer(
    ops: &[Instruction],
    graph: &BTreeSet<String>,
    budget: &mut Budget,
    depth: usize,
) -> Result<bool> {
    let mut found = false;
    for op in ops {
        budget.visit(depth)?;
        match op {
            Instruction::Let { value, .. }
            | Instruction::SetNew { value, .. }
            | Instruction::Return(value) => {
                found |= broken_expression(value, &BTreeSet::new(), graph, budget, depth + 1)?
            }
            Instruction::If {
                condition,
                then_body,
                else_body,
            } => {
                found |= broken_expression(condition, &BTreeSet::new(), graph, budget, depth + 1)?;
                found |= graph_consumer(then_body, graph, budget, depth + 1)?;
                found |= graph_consumer(else_body, graph, budget, depth + 1)?;
            }
            Instruction::TryCatch { body, handler } => {
                found |= graph_consumer(body, graph, budget, depth + 1)?;
                found |= graph_consumer(handler, graph, budget, depth + 1)?;
            }
            Instruction::ForEach { body, .. } => {
                found |= graph_consumer(body, graph, budget, depth + 1)?
            }
            Instruction::Insert { fields, .. } | Instruction::Put { fields, .. } => {
                for value in fields.values() {
                    found |= broken_expression(value, &BTreeSet::new(), graph, budget, depth + 1)?;
                }
            }
            Instruction::Delete { key, .. } | Instruction::Call { args: key, .. } => {
                for value in key {
                    found |= broken_expression(value, &BTreeSet::new(), graph, budget, depth + 1)?;
                }
            }
            Instruction::Raise => {}
        }
    }
    Ok(found)
}
fn routine_closure(
    catalog: &AdminCatalog,
    seeds: &BTreeSet<String>,
    graph: &BTreeSet<String>,
    budget: &mut Budget,
) -> Result<BTreeSet<String>> {
    let mut removed = seeds.clone();
    if !graph.is_empty() {
        for routine in &catalog.routines {
            if graph_consumer(&routine.body, graph, budget, 0)? {
                removed.insert(routine.name.clone());
            }
        }
    }
    let calls = call_graph(catalog, budget)?;
    let mut callers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (caller, callees) in calls {
        for callee in callees {
            callers.entry(callee).or_default().push(caller.clone());
        }
    }
    let mut queue: VecDeque<_> = removed.iter().cloned().collect();
    while let Some(callee) = queue.pop_front() {
        budget.visit(0)?;
        for caller in callers.get(&callee).into_iter().flatten() {
            if removed.insert(caller.clone()) {
                queue.push_back(caller.clone());
            }
        }
    }
    Ok(removed)
}
fn revoke(policy: &mut AccessPolicy) {
    // Inherited field/path denials participate even when a grant cannot authorize.
    // Retaining them prevents revocation of one candidate broadening another candidate.
    policy.read = false;
    policy.write = false;
    policy.export_volatile = false;
    policy.constraint_probe = false;
    policy.using = None;
    policy.check = None;
}
fn prune_routines(
    catalog: &mut AdminCatalog,
    original: &AdminCatalog,
    target: Option<(&str, Option<&str>)>,
    seeds: &BTreeSet<String>,
    graph: &BTreeSet<String>,
    affected: &mut BTreeSet<String>,
    budget: &mut Budget,
) -> Result<()> {
    let routines = routine_closure(original, seeds, graph, budget)?;
    let walk = target.map(|(table, column)| Walk {
        catalog: original,
        table,
        column,
        replacement: None,
    });
    for name in &routines {
        affected.insert(format!("routine:{name}"));
        catalog.routine_sources.remove(name);
        catalog.routine_source_stale.remove(name);
    }
    catalog
        .routines
        .retain(|routine| !routines.contains(&routine.name));
    catalog.triggers.retain(|trigger| {
        let remove = routines.contains(&trigger.routine)
            || target.is_some_and(|(table, column)| column.is_none() && trigger.table == table);
        if remove {
            affected.insert(format!("trigger:{}", trigger.name));
        }
        !remove
    });
    for table in &mut catalog.tables {
        let mut checks = Vec::new();
        for mut check in std::mem::take(&mut table.checks) {
            let invalid = broken_expression(&check, &routines, graph, budget, 0)?
                || if let Some(walk) = &walk {
                    walk.expression(
                        &mut check,
                        Some(&table.name),
                        &Bindings::default(),
                        &BTreeSet::new(),
                        budget,
                        0,
                    )?
                } else {
                    false
                };
            if invalid {
                affected.insert(format!("table:{}", table.name));
            } else {
                checks.push(check);
            }
        }
        table.checks = checks;
    }
    for grant in &mut catalog.grants {
        let invalid = broken_policy(&grant.policy, &routines, graph, budget)?
            || grant
                .resource
                .strip_prefix("@routine:")
                .is_some_and(|name| routines.contains(name))
            || if let Some(walk) = &walk {
                walk.policy(&mut grant.policy.clone(), &grant.resource, budget)?
            } else {
                false
            };
        if invalid {
            affected.insert(format!(
                "grant:{}:{}:{}",
                grant.principal, grant.tenant, grant.resource
            ));
            revoke(&mut grant.policy);
        }
    }
    for role in &mut catalog.roles {
        for (resource, policy) in &mut role.grants {
            let invalid = broken_policy(policy, &routines, graph, budget)?
                || resource
                    .strip_prefix("@routine:")
                    .is_some_and(|name| routines.contains(name))
                || if let Some(walk) = &walk {
                    walk.policy(&mut policy.clone(), resource, budget)?
                } else {
                    false
                };
            if invalid {
                affected.insert(format!("role:{}:{}", role.tenant, role.name));
                revoke(policy);
            }
        }
    }
    Ok(())
}

/// Remove schema dependencies precisely; edge collections retain their records as relational data.
pub(super) fn cascade_drop(
    catalog: &mut AdminCatalog,
    table: &str,
    column: Option<&str>,
) -> Result<(Vec<String>, Vec<String>)> {
    let initial = dependencies(catalog, table, column)?;
    let original = catalog.clone();
    let mut next = catalog.clone();
    let mut affected: BTreeSet<_> = initial.into_iter().collect();
    let seeds: BTreeSet<_> = affected
        .iter()
        .filter_map(|label| label.strip_prefix("routine:").map(str::to_string))
        .collect();
    let target = original
        .tables
        .iter()
        .find(|t| t.name == table)
        .ok_or(Error::NotFound)?;
    let mut graph = BTreeSet::new();
    let mut budget = Budget(0);
    for descriptor in &mut next.tables {
        budget.visit(0)?;
        let own = descriptor.name == table;
        let before = descriptor.foreign_keys.len();
        descriptor.foreign_keys.retain(|foreign| {
            !(own && column.is_some_and(|c| foreign.columns.iter().any(|name| name == c))
                || foreign.parent_table == table
                    && column.is_none_or(|c| foreign.parent_columns.iter().any(|name| name == c)))
        });
        let mut changed = before != descriptor.foreign_keys.len();
        if own && let Some(column) = column {
            let before = descriptor.unique.len();
            descriptor
                .unique
                .retain(|group| !group.iter().any(|name| name == column));
            changed |= before != descriptor.unique.len();
            descriptor.hidden_fields.remove(column);
        }
        if let Some(edge) = &descriptor.edge {
            let endpoint = edge.from_table == table || edge.to_table == table;
            let invalid = endpoint
                && column.is_none_or(|c| target.primary_key.iter().any(|name| name == c))
                || own
                    && column.is_some_and(|c| {
                        edge.from_columns
                            .iter()
                            .chain(&edge.to_columns)
                            .any(|name| name == c)
                    });
            if invalid {
                descriptor.edge = None;
                graph.insert(descriptor.name.clone());
                changed = true;
            }
        }
        let owned_index =
            |name: &str| affected.contains(&format!("index:{}:{name}", descriptor.name));
        descriptor.indexes.retain(|index| !owned_index(&index.name));
        descriptor
            .json_indexes
            .retain(|index| !owned_index(&index.name));
        descriptor.search.retain(|index| !owned_index(&index.name));
        if changed {
            affected.insert(format!("table:{}", descriptor.name));
        }
    }
    prune_routines(
        &mut next,
        &original,
        Some((table, column)),
        &seeds,
        &graph,
        &mut affected,
        &mut budget,
    )?;
    let warnings = graph.iter().map(|name| format!("table:{name}: CASCADE removes the graph endpoint definition and adjacency structures; canonical records remain available relationally")).collect();
    *catalog = next;
    Ok((affected.into_iter().collect(), warnings))
}

pub(super) fn row_map_dependencies(catalog: &AdminCatalog, table: &str) -> Result<Vec<String>> {
    fn writes(ops: &[Instruction], table: &str, budget: &mut Budget, depth: usize) -> Result<bool> {
        let mut found = false;
        for op in ops {
            budget.visit(depth)?;
            match op {
                Instruction::Insert { table: name, .. } | Instruction::Put { table: name, .. } => {
                    found |= name == table
                }
                Instruction::ForEach { body, .. } => {
                    found |= writes(body, table, budget, depth + 1)?
                }
                Instruction::If {
                    then_body,
                    else_body,
                    ..
                } => {
                    found |= writes(then_body, table, budget, depth + 1)?;
                    found |= writes(else_body, table, budget, depth + 1)?;
                }
                Instruction::TryCatch { body, handler } => {
                    found |= writes(body, table, budget, depth + 1)?;
                    found |= writes(handler, table, budget, depth + 1)?;
                }
                _ => {}
            }
        }
        Ok(found)
    }
    let mut budget = Budget(0);
    let mut seeds = BTreeSet::new();
    for routine in &catalog.routines {
        if writes(&routine.body, table, &mut budget, 0)? {
            seeds.insert(routine.name.clone());
        }
    }
    Ok(
        routine_closure(catalog, &seeds, &BTreeSet::new(), &mut budget)?
            .into_iter()
            .map(|name| format!("routine:{name}"))
            .collect(),
    )
}
pub(super) fn cascade_routines(
    catalog: &mut AdminCatalog,
    labels: &[String],
) -> Result<Vec<String>> {
    let original = catalog.clone();
    let mut next = catalog.clone();
    let mut affected = BTreeSet::new();
    let seeds = labels
        .iter()
        .filter_map(|label| label.strip_prefix("routine:").map(str::to_string))
        .collect();
    prune_routines(
        &mut next,
        &original,
        None,
        &seeds,
        &BTreeSet::new(),
        &mut affected,
        &mut Budget(0),
    )?;
    *catalog = next;
    Ok(affected.into_iter().collect())
}

/// Positional endpoint and procedural keys cannot silently acquire a different meaning.
pub(super) fn changed_primary_key(
    catalog: &mut AdminCatalog,
    table: &str,
    primary_changed: bool,
    cascade: bool,
) -> Result<(Vec<String>, Vec<String>)> {
    let original = catalog.clone();
    let target = original
        .tables
        .iter()
        .find(|t| t.name == table)
        .ok_or(Error::NotFound)?;
    let seeds: BTreeSet<_> = if primary_changed {
        dependencies(&original, table, None)?
            .into_iter()
            .filter_map(|label| label.strip_prefix("routine:").map(str::to_string))
            .collect()
    } else {
        BTreeSet::new()
    };
    let mut next = original.clone();
    let mut graph = BTreeSet::new();
    let mut affected = BTreeSet::new();
    let mut budget = Budget(0);
    for descriptor in &mut next.tables {
        budget.visit(0)?;
        if primary_changed
            && descriptor
                .edge
                .as_ref()
                .is_some_and(|edge| edge.from_table == table || edge.to_table == table)
        {
            graph.insert(descriptor.name.clone());
            descriptor.edge = None;
            affected.insert(format!("table:{}", descriptor.name));
        }
        let before = descriptor.foreign_keys.len();
        descriptor.foreign_keys.retain(|foreign| {
            foreign.parent_table != table
                || foreign.parent_columns == target.primary_key
                || target.unique.contains(&foreign.parent_columns)
        });
        if before != descriptor.foreign_keys.len() {
            affected.insert(format!("table:{}", descriptor.name));
        }
    }
    if !cascade && (!affected.is_empty() || !seeds.is_empty()) {
        affected.extend(seeds.iter().map(|name| format!("routine:{name}")));
        return Err(Error::Validation(format!(
            "{} changes require explicit dependent definition replacement or CASCADE: {}",
            if primary_changed {
                "primary-key"
            } else {
                "unique-constraint"
            },
            affected.into_iter().collect::<Vec<_>>().join(", ")
        )));
    }
    prune_routines(
        &mut next,
        &original,
        None,
        &seeds,
        &graph,
        &mut affected,
        &mut budget,
    )?;
    let warnings = graph.iter().map(|name|format!("table:{name}: CASCADE removes the graph endpoint definition after a primary-key change; canonical records remain available relationally")).collect();
    *catalog = next;
    Ok((affected.into_iter().collect(), warnings))
}

/// Charge bounded catalog inspection to the transaction before structural traversals.
pub(super) fn inspection_work(catalog: &AdminCatalog) -> Result<u64> {
    let mut budget = Budget(0);
    let mut calls = BTreeSet::new();
    for table in &catalog.tables {
        budget.visit(0)?;
        for _ in &table.columns {
            budget.visit(0)?;
        }
        for _ in &table.foreign_keys {
            budget.visit(0)?;
        }
        for _ in table
            .indexes
            .iter()
            .map(|_| ())
            .chain(table.search.iter().map(|_| ()))
            .chain(table.json_indexes.iter().map(|_| ()))
        {
            budget.visit(0)?;
        }
        for expression in &table.checks {
            expression_calls(expression, &mut calls, &mut budget, 0)?;
        }
    }
    for routine in &catalog.routines {
        routine_calls(&routine.body, &mut calls, &mut budget, 0)?;
    }
    for policy in catalog
        .grants
        .iter()
        .map(|grant| &grant.policy)
        .chain(catalog.roles.iter().flat_map(|role| role.grants.values()))
    {
        budget.visit(0)?;
        for expression in [&policy.using, &policy.check].into_iter().flatten() {
            expression_calls(expression, &mut calls, &mut budget, 0)?;
        }
    }
    Ok(budget.0 as u64 + 1)
}

/// Referencing objects, excluding the target collection except for its own column constraints.
pub(super) fn dependencies(
    catalog: &AdminCatalog,
    table: &str,
    column: Option<&str>,
) -> Result<Vec<String>> {
    walk_catalog(&mut catalog.clone(), catalog, table, column, None)
}

pub(super) fn rename_table(
    catalog: &mut AdminCatalog,
    old: &str,
    new: &str,
) -> Result<Vec<String>> {
    if old == new || catalog.tables.iter().any(|table| table.name == new) {
        return Err(Error::Constraint);
    }
    let mut next = catalog.clone();
    let affected = walk_catalog(&mut next, catalog, old, None, Some(new))?;
    *catalog = next;
    Ok(affected)
}

pub(super) fn rename_column(
    catalog: &mut AdminCatalog,
    table: &str,
    old: &str,
    new: &str,
) -> Result<Vec<String>> {
    if old == new
        || catalog
            .tables
            .iter()
            .find(|candidate| candidate.name == table)
            .is_some_and(|table| table.columns.iter().any(|column| column.name == new))
    {
        return Err(Error::Constraint);
    }
    let mut next = catalog.clone();
    let affected = walk_catalog(&mut next, catalog, table, Some(old), Some(new))?;
    *catalog = next;
    Ok(affected)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_dotted_bindings_keep_working_after_column_rename_without_rewriting_literals() {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path(), [81; 32]).unwrap();
        let session = database.admin_session("tenant");
        let literal = "analytics.items row.part.title title";
        let mut tx = database.begin(&session).unwrap();
        tx.create_namespace("analytics").unwrap();
        tx.create_table(table("analytics.items")).unwrap();
        tx.insert(
            "analytics.items",
            Row::from([
                ("id".into(), Value::Int(1)),
                ("title".into(), Value::Text("preserved".into())),
            ]),
        )
        .unwrap();
        tx.register_routine(Routine {
            name: "dotted_reader".into(),
            params: vec![],
            param_types: vec![],
            return_type: Some(DataType::Text),
            read_only: true,
            body: vec![
                Instruction::ForEach {
                    table: "analytics.items".into(),
                    binding: "row.part".into(),
                    body: vec![Instruction::Return(Expr::Column("row.part.title".into()))],
                },
                Instruction::Return(Expr::Literal(Value::Text(literal.into()))),
            ],
        })
        .unwrap();
        tx.commit("dotted-fixture").unwrap();
        let mut tx = database.begin(&session).unwrap();
        assert_eq!(
            tx.call("dotted_reader", &[]).unwrap().value(),
            &Value::Text("preserved".into())
        );
        let catalog = tx.admin_catalog().unwrap();
        let migration = SchemaMigration {
            catalog_epoch: catalog.catalog_epoch,
            security_epoch: catalog.security_epoch,
            changes: vec![SchemaChange::RenameColumn {
                table: "analytics.items".into(),
                column: "title".into(),
                new_name: "label".into(),
            }],
            cascade: false,
        };
        let preview = tx.apply_migration(&migration).unwrap();
        assert!(preview.affected.contains(&"routine:dotted_reader".into()));
        let catalog = tx.admin_catalog().unwrap();
        let Instruction::ForEach { body, .. } = &catalog.routines[0].body[0] else {
            panic!("native loop");
        };
        assert_eq!(
            body[0],
            Instruction::Return(Expr::Column("row.part.label".into()))
        );
        assert_eq!(
            catalog.routines[0].body[1],
            Instruction::Return(Expr::Literal(Value::Text(literal.into())))
        );
        assert_eq!(
            tx.call("dotted_reader", &[]).unwrap().value(),
            &Value::Text("preserved".into())
        );
        tx.commit("dotted-rename").unwrap();
        let mut tx = database.begin(&session).unwrap();
        assert_eq!(
            tx.call("dotted_reader", &[]).unwrap().value(),
            &Value::Text("preserved".into())
        );
    }
    #[test]
    fn cascade_closes_routine_graph_and_revokes_only_affected_grants() {
        let parent = table("parent");
        let mut child = table("child");
        child.foreign_keys.push(ForeignKey {
            on_delete: Default::default(),
            columns: vec!["id".into()],
            parent_table: "parent".into(),
            parent_columns: vec!["id".into()],
        });
        child.checks.push(Expr::Call {
            name: "caller".into(),
            args: vec![],
        });
        let mut edges = table("edges");
        edges.edge = Some(EdgeType {
            on_delete: Default::default(),
            from_table: "parent".into(),
            to_table: "parent".into(),
            from_columns: vec!["id".into()],
            to_columns: vec!["id".into()],
        });
        let mut leaf = routine(vec![Instruction::ForEach {
            table: "parent".into(),
            binding: "row".into(),
            body: vec![],
        }]);
        leaf.name = "leaf".into();
        let mut caller = routine(vec![Instruction::Call {
            routine: "leaf".into(),
            args: vec![],
        }]);
        caller.name = "caller".into();
        let mut graph = routine(vec![Instruction::Return(Expr::Call {
            name: "GRAPH_EXISTS".into(),
            args: vec![Expr::Literal(Value::Text("edges".into()))],
        })]);
        graph.name = "graph_reader".into();
        let policy = AccessPolicy {
            read: true,
            using: Some(Expr::Call {
                name: "caller".into(),
                args: vec![],
            }),
            denied_fields: BTreeSet::from(["title".into()]),
            ..Default::default()
        };
        let untouched = AccessPolicy {
            read: true,
            ..Default::default()
        };
        let mut catalog = AdminCatalog {
            tables: vec![parent, child, edges],
            routines: vec![leaf, caller, graph],
            roles: vec![Role {
                tenant: "tenant".into(),
                name: "role".into(),
                grants: BTreeMap::from([
                    ("child".into(), policy.clone()),
                    ("untouched".into(), untouched.clone()),
                ]),
                ..Default::default()
            }],
            grants: vec![PrincipalGrant {
                principal: "reader".into(),
                tenant: "tenant".into(),
                resource: "child".into(),
                policy,
            }],
            routine_sources: BTreeMap::from([("caller".into(), "authored".into())]),
            routine_source_stale: BTreeSet::from(["caller".into()]),
            ..Default::default()
        };
        let (affected, warnings) = cascade_drop(&mut catalog, "parent", None).unwrap();
        assert!(catalog.routines.is_empty());
        assert!(catalog.routine_sources.is_empty());
        assert!(catalog.routine_source_stale.is_empty());
        assert!(catalog.tables[1].foreign_keys.is_empty());
        assert!(catalog.tables[1].checks.is_empty());
        assert!(catalog.tables[2].edge.is_none());
        assert!(!catalog.grants[0].policy.read);
        assert!(catalog.grants[0].policy.using.is_none());
        assert!(catalog.grants[0].policy.denied_fields.contains("title"));
        assert!(!catalog.roles[0].grants["child"].read);
        assert_eq!(catalog.roles[0].grants["untouched"], untouched);
        for label in [
            "routine:leaf",
            "routine:caller",
            "routine:graph_reader",
            "table:child",
            "table:edges",
            "grant:reader:tenant:child",
            "role:tenant:role",
        ] {
            assert!(affected.contains(&label.into()), "missing {label}");
        }
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("canonical records remain"))
        );
    }

    #[test]
    fn adding_a_column_depends_on_full_row_writers_and_callers_but_not_plain_scans() {
        let mut writer = routine(vec![Instruction::Put {
            table: "items".into(),
            fields: BTreeMap::new(),
        }]);
        writer.name = "writer".into();
        let mut caller = routine(vec![Instruction::Call {
            routine: "writer".into(),
            args: vec![],
        }]);
        caller.name = "caller".into();
        let mut reader = routine(vec![Instruction::ForEach {
            table: "items".into(),
            binding: "row".into(),
            body: vec![],
        }]);
        reader.name = "reader".into();
        let catalog = AdminCatalog {
            tables: vec![table("items")],
            routines: vec![writer, caller, reader],
            ..Default::default()
        };
        assert_eq!(
            row_map_dependencies(&catalog, "items").unwrap(),
            vec!["routine:caller", "routine:writer"]
        );
    }

    #[test]
    fn removing_a_unique_key_cascades_only_its_foreign_keys_and_keeps_graph_endpoints() {
        let parent = table("parent");
        let mut child = table("child");
        child.foreign_keys.push(ForeignKey {
            on_delete: Default::default(),
            columns: vec!["title".into()],
            parent_table: "parent".into(),
            parent_columns: vec!["title".into()],
        });
        let mut edge = table("edge");
        edge.edge = Some(EdgeType {
            on_delete: Default::default(),
            from_table: "parent".into(),
            to_table: "parent".into(),
            from_columns: vec!["id".into()],
            to_columns: vec!["id".into()],
        });
        let mut catalog = AdminCatalog {
            tables: vec![parent, child, edge],
            ..Default::default()
        };
        let before = serde_json::to_string(&catalog).unwrap();
        assert!(changed_primary_key(&mut catalog, "parent", false, false).is_err());
        assert_eq!(serde_json::to_string(&catalog).unwrap(), before);
        let (affected, warnings) =
            changed_primary_key(&mut catalog, "parent", false, true).unwrap();
        assert_eq!(affected, vec!["table:child"]);
        assert!(warnings.is_empty());
        assert!(catalog.tables[1].foreign_keys.is_empty());
        assert!(catalog.tables[2].edge.is_some());
    }
    fn table(name: &str) -> Table {
        Table::new(
            name,
            vec![
                Column {
                    name: "id".into(),
                    data_type: DataType::Int,
                    nullable: false,
                },
                Column {
                    name: "title".into(),
                    data_type: DataType::Text,
                    nullable: false,
                },
            ],
            vec!["id".into()],
            StoragePolicy::Durable,
        )
    }
    fn routine(body: Vec<Instruction>) -> Routine {
        Routine {
            name: "reader".into(),
            params: vec!["title".into()],
            param_types: vec![DataType::Text],
            return_type: None,
            read_only: false,
            body,
        }
    }
    #[test]
    fn aliases_and_replacement_maps_change_but_literals_and_local_variables_do_not() {
        let mut catalog = AdminCatalog {
            tables: vec![table("items")],
            routines: vec![routine(vec![
                Instruction::ForEach {
                    table: "items".into(),
                    binding: "r".into(),
                    body: vec![Instruction::Put {
                        table: "items".into(),
                        fields: BTreeMap::from([
                            ("id".into(), Expr::Column("r.id".into())),
                            ("title".into(), Expr::Column("r.title".into())),
                        ]),
                    }],
                },
                Instruction::Return(Expr::Literal(Value::Text("items title r.title".into()))),
                Instruction::Let {
                    name: "local".into(),
                    value: Expr::Column("title".into()),
                },
            ])],
            ..AdminCatalog::default()
        };
        let affected = rename_column(&mut catalog, "items", "title", "label").unwrap();
        assert!(affected.contains(&"routine:reader".into()));
        let Instruction::ForEach { body, .. } = &catalog.routines[0].body[0] else {
            panic!()
        };
        let Instruction::Put { fields, .. } = &body[0] else {
            panic!()
        };
        assert_eq!(fields["label"], Expr::Column("r.label".into()));
        assert_eq!(
            catalog.routines[0].body[1],
            Instruction::Return(Expr::Literal(Value::Text("items title r.title".into())))
        );
        assert_eq!(
            catalog.routines[0].body[2],
            Instruction::Let {
                name: "local".into(),
                value: Expr::Column("title".into())
            }
        );
    }
    #[test]
    fn shared_triggers_and_reused_bindings_are_rejected_without_partial_mutation() {
        let mut catalog = AdminCatalog {
            tables: vec![table("a"), table("b")],
            routines: vec![routine(vec![Instruction::SetNew {
                field: "title".into(),
                value: Expr::Literal(Value::Text("title".into())),
            }])],
            triggers: ["a", "b"]
                .into_iter()
                .map(|name| Trigger {
                    name: format!("t_{name}"),
                    table: name.into(),
                    event: TriggerEvent::Insert,
                    timing: TriggerTiming::Before,
                    order: 0,
                    routine: "reader".into(),
                })
                .collect(),
            ..AdminCatalog::default()
        };
        let before = serde_json::to_string(&catalog).unwrap();
        assert!(rename_column(&mut catalog, "a", "title", "label").is_err());
        assert_eq!(serde_json::to_string(&catalog).unwrap(), before);
        catalog.triggers.clear();
        catalog.routines[0].body = vec![
            Instruction::ForEach {
                table: "a".into(),
                binding: "r".into(),
                body: vec![],
            },
            Instruction::ForEach {
                table: "b".into(),
                binding: "r".into(),
                body: vec![],
            },
            Instruction::Return(Expr::Column("r.title".into())),
        ];
        assert!(rename_column(&mut catalog, "a", "title", "label").is_err());
    }
    #[test]
    fn table_references_and_policy_fields_are_structural_and_dynamic_references_fail_closed() {
        let mut policy = AccessPolicy {
            read: true,
            denied_fields: BTreeSet::from(["title".into()]),
            denied_paths: BTreeMap::from([("title".into(), vec!["$.title".into()])]),
            using: Some(Expr::eq(
                Expr::Column("title".into()),
                Expr::Literal(Value::Text("title".into())),
            )),
            ..AccessPolicy::default()
        };
        let mut catalog = AdminCatalog {
            tables: vec![table("items")],
            grants: vec![PrincipalGrant {
                principal: "reader".into(),
                tenant: "team".into(),
                resource: "items".into(),
                policy: policy.clone(),
            }],
            roles: vec![Role {
                tenant: "team".into(),
                name: "role".into(),
                grants: BTreeMap::from([("items".into(), policy.clone())]),
                ..Role::default()
            }],
            routines: vec![routine(vec![Instruction::Return(Expr::Call {
                name: "GRAPH_EXISTS".into(),
                args: vec![Expr::Literal(Value::Text("items".into()))],
            })])],
            ..AdminCatalog::default()
        };
        rename_column(&mut catalog, "items", "title", "label").unwrap();
        policy.denied_fields = BTreeSet::from(["label".into()]);
        policy.denied_paths = BTreeMap::from([("label".into(), vec!["$.title".into()])]);
        policy.using = Some(Expr::eq(
            Expr::Column("label".into()),
            Expr::Literal(Value::Text("title".into())),
        ));
        assert_eq!(catalog.grants[0].policy, policy);
        rename_table(&mut catalog, "items", "products").unwrap();
        assert_eq!(catalog.grants[0].resource, "products");
        assert!(catalog.roles[0].grants.contains_key("products"));
        let Instruction::Return(Expr::Call { args, .. }) = &catalog.routines[0].body[0] else {
            panic!()
        };
        assert_eq!(args[0], Expr::Literal(Value::Text("products".into())));
        catalog.routines[0].body = vec![Instruction::Return(Expr::Call {
            name: "GRAPH_EXISTS".into(),
            args: vec![Expr::Param(0)],
        })];
        assert!(dependencies(&catalog, "products", None).is_err());
    }
    #[test]
    fn search_index_consumers_are_dependencies_and_scoped_query_literals_are_never_rewritten() {
        let mut items = table("items");
        items
            .search
            .push(SearchIndex::new("text", [("title".into(), 1.0)]));
        let mut catalog = AdminCatalog {
            tables: vec![items],
            routines: vec![routine(vec![Instruction::Return(Expr::Call {
                name: "SEARCH_MATCH".into(),
                args: vec![
                    Expr::Literal(Value::Text("items".into())),
                    Expr::Literal(Value::Text("text".into())),
                    Expr::Literal(Value::Int(1)),
                    Expr::Literal(Value::Text("title".into())),
                ],
            })])],
            ..AdminCatalog::default()
        };
        assert_eq!(
            dependencies(&catalog, "items", Some("title")).unwrap(),
            vec!["index:items:text", "routine:reader"]
        );
        rename_column(&mut catalog, "items", "title", "label").unwrap();
        assert_eq!(catalog.tables[0].search[0].fields["label"], 1.0);
        let Instruction::Return(Expr::Call { args, .. }) = &mut catalog.routines[0].body[0] else {
            panic!()
        };
        assert_eq!(args[3], Expr::Literal(Value::Text("title".into())));
        args[3] = Expr::Literal(Value::Text("label:hello".into()));
        let before = serde_json::to_string(&catalog).unwrap();
        assert!(rename_column(&mut catalog, "items", "label", "heading").is_err());
        assert_eq!(serde_json::to_string(&catalog).unwrap(), before);
    }
    #[test]
    fn renaming_or_dropping_a_settings_column_keeps_the_catalog_valid() {
        let mut items = table("items");
        let other = items
            .columns
            .iter()
            .map(|column| column.name.clone())
            .find(|name| name != "title")
            .unwrap();
        let mut index = SearchIndex::new("text", [("title".into(), 1.0)]);
        index.settings.facets = vec![FacetSetting {
            field: other.clone(),
            kind: FacetKind::Terms,
            size: 10,
            order: FacetOrder::Count,
        }];
        index.settings.distinct = Some(other.clone());
        index.settings.custom_ranking = vec![CustomRank {
            field: other.clone(),
            descending: true,
        }];
        index.settings.attribute_order = vec!["title".into()];
        index.settings.default_highlight = vec!["title".into()];
        index.settings.snippets.insert("title".into(), 8);
        index.settings.typo.disabled_fields.insert("title".into());
        items.search.push(index);
        let mut catalog = AdminCatalog {
            tables: vec![items],
            ..AdminCatalog::default()
        };
        // A column only a setting names is a dependency of the index, so it cannot be
        // dropped from under it.
        assert!(
            dependencies(&catalog, "items", Some(&other))
                .unwrap()
                .contains(&"index:items:text".to_string())
        );
        rename_column(&mut catalog, "items", &other, "renamed").unwrap();
        rename_column(&mut catalog, "items", "title", "label").unwrap();
        let settings = &catalog.tables[0].search[0].settings;
        assert_eq!(settings.facets[0].field, "renamed");
        assert_eq!(settings.distinct.as_deref(), Some("renamed"));
        assert_eq!(settings.custom_ranking[0].field, "renamed");
        assert_eq!(settings.attribute_order, ["label"]);
        assert_eq!(settings.default_highlight, ["label"]);
        assert_eq!(settings.snippets["label"], 8);
        assert!(settings.typo.disabled_fields.contains("label"));
        // Every name the settings hold is still a column: the catalog loads again.
        let mut renamed = catalog.tables[0].clone();
        let columns = renamed.columns.clone();
        crate::engine::search::validate_settings(&columns, &mut renamed.search[0]).unwrap();
    }
}
