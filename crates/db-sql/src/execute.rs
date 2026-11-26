use std::{
    cell::Cell,
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use db_core::{
    BinaryOp, DataType, Datum, Error, Expr, IndexState, Key, LabeledRow, Provenance, Relation,
    Result, Table, Transaction, Value,
};
use sqlparser::ast::{
    self, AssignmentTarget, FromTable, GroupByExpr, JoinConstraint, JoinOperator, LimitClause,
    OrderByKind, OrderBySort, SelectItem, SetExpr, Statement, TableFactor,
};

use crate::{
    LabeledResult,
    bind::{
        Aggregate, Binder, Correlated, Outer, Precomputed, Resolved, Scope, Subqueries,
        SubqueryKind, assignment_name, columns, ident, object_name, qualifier_name, subquery_value,
        table_name,
    },
    ddl, singleton, unsupported,
};

mod join;
mod recursive;
mod streaming;
mod window;
use join::{Join, JoinKind};

pub(crate) fn run(
    tx: &mut Transaction,
    statement: &Statement,
    params: &[Datum],
) -> Result<LabeledResult> {
    tx.charge(1)?;
    match statement {
        Statement::Query(query) => select(tx, query, params, false),
        Statement::CreateTable(create) => {
            ddl::create_table(tx, create)?;
            Ok(LabeledResult::affected(0))
        }
        Statement::CreateIndex(create) => {
            ddl::create_index(tx, create)?;
            Ok(LabeledResult::affected(0))
        }
        Statement::CreateSchema {
            schema_name: ast::SchemaName::Simple(name),
            or_replace: false,
            if_not_exists: false,
            with: None,
            options: None,
            default_collate_spec: None,
            clone: None,
        } => {
            tx.create_namespace(&object_name(name)?)?;
            Ok(LabeledResult::affected(0))
        }
        Statement::Insert(insert) => insert_rows(tx, insert, params),
        Statement::Update(update) => update_rows(tx, update, params),
        Statement::Delete(delete) => delete_rows(tx, delete, params),
        Statement::Call(function) => {
            let scope = Scope::default();
            let expression = Binder::new(&scope, Some(tx), params)
                .bind(&ast::Expr::Function(function.clone()))?;
            let Expr::Call { args, .. } = expression else {
                return Err(unsupported("CALL expression"));
            };
            let args = args
                .iter()
                .map(|expr| tx.evaluate(expr, &LabeledRow::default(), params))
                .collect::<Result<Vec<_>>>()?;
            let result = tx.call(&object_name(&function.name)?, &args)?;
            let provenance = result.provenance();
            Ok(LabeledResult {
                columns: vec!["result".into()],
                relation: singleton([("result".into(), result)], provenance),
                affected: 0,
            })
        }
        Statement::Explain {
            statement,
            analyze: false,
            verbose: false,
            estimate: false,
            format: None,
            options: None,
            ..
        } => {
            let Statement::Query(query) = statement.as_ref() else {
                return Err(unsupported("EXPLAIN supports SELECT only"));
            };
            select(tx, query, params, true)
        }
        Statement::Drop {
            object_type: ast::ObjectType::Index,
            if_exists: false,
            names,
            cascade: false,
            restrict: false,
            purge: false,
            temporary: false,
            table: Some(table),
        } => {
            let [name] = names.as_slice() else {
                return Err(unsupported("DROP INDEX of several indexes"));
            };
            tx.drop_index(&object_name(table)?, &object_name(name)?)?;
            Ok(LabeledResult::affected(0))
        }
        Statement::DropFunction(ast::DropFunction {
            if_exists: false,
            func_desc: routines,
            drop_behavior,
        })
        | Statement::DropProcedure {
            if_exists: false,
            proc_desc: routines,
            drop_behavior,
        } => {
            let [ast::FunctionDesc { name, args: None }] = routines.as_slice() else {
                return Err(unsupported(
                    "DROP of several routines or a routine signature",
                ));
            };
            let cascade = matches!(drop_behavior, Some(ast::DropBehavior::Cascade));
            tx.drop_routine(&object_name(name)?, cascade)?;
            Ok(LabeledResult::affected(0))
        }
        Statement::Drop {
            object_type: ast::ObjectType::Table,
            if_exists: false,
            names,
            cascade,
            restrict: _,
            purge: false,
            temporary: false,
            table: None,
        } => {
            let [name] = names.as_slice() else {
                return Err(unsupported("DROP TABLE of several tables"));
            };
            let table = table_name(tx, name)?;
            // The core migration path owns dependency checks, cascade and grant cleanup.
            // ponytail: reads the whole admin catalog for its two epochs.
            let catalog = tx.admin_catalog()?;
            tx.apply_migration(&db_core::SchemaMigration {
                catalog_epoch: catalog.catalog_epoch,
                security_epoch: catalog.security_epoch,
                changes: vec![db_core::SchemaChange::DropTable { table }],
                cascade: *cascade,
            })?;
            Ok(LabeledResult::affected(0))
        }
        Statement::AlterTable(ast::AlterTable {
            name,
            if_exists: false,
            only: false,
            operations,
            location: None,
            on_cluster: None,
            table_type: None,
            ..
        }) => alter_table(tx, name, operations, params),
        Statement::Grant(ast::Grant {
            privileges,
            objects,
            grantees,
            with_grant_option: false,
            as_grantor: None,
            granted_by: None,
            current_grants: None,
        }) => table_privileges(tx, privileges, objects.as_ref(), grantees, true),
        Statement::Revoke(ast::Revoke {
            grant_option_for: false,
            privileges,
            objects,
            grantees,
            granted_by: None,
            cascade: None,
        }) => table_privileges(tx, privileges, objects.as_ref(), grantees, false),
        Statement::DropTrigger(ast::DropTrigger {
            if_exists: false,
            trigger_name,
            table_name: None,
            option: None,
        }) => {
            tx.drop_trigger(&object_name(trigger_name)?)?;
            Ok(LabeledResult::affected(0))
        }
        _ => Err(unsupported(
            "SQL statement; transaction control uses the native session protocol",
        )),
    }
}

/// ALTER TABLE through the schema-migration path, which owns dependency checks, row
/// rewrites, constraint revalidation and index rebuilds. Every action in one statement
/// is one atomic migration.
fn alter_table(
    tx: &mut Transaction,
    name: &ast::ObjectName,
    operations: &[ast::AlterTableOperation],
    params: &[Datum],
) -> Result<LabeledResult> {
    use ast::{AlterColumnOperation, AlterTableOperation, ColumnOption};
    use db_core::SchemaChange;
    let table = table_name(tx, name)?;
    let mut cascade = false;
    let mut changes = Vec::new();
    for operation in operations {
        changes.push(match operation {
            AlterTableOperation::AddColumn {
                if_not_exists: false,
                column_def,
                column_position: None,
                ..
            } => {
                let mut nullable = true;
                let mut default = None;
                for option in &column_def.options {
                    match &option.option {
                        ColumnOption::Null => nullable = true,
                        ColumnOption::NotNull => nullable = false,
                        // The value backfills existing rows; no default is stored for
                        // later inserts.
                        ColumnOption::Default(value) if default.is_none() => {
                            let scope = Scope::default();
                            let bound = Binder::new(&scope, Some(tx), params).bind(value)?;
                            let datum = tx.evaluate(&bound, &LabeledRow::default(), params)?;
                            if datum.provenance() != Provenance::Durable {
                                return Err(Error::MixedDurability);
                            }
                            default = Some(datum.value().clone());
                        }
                        _ => {
                            return Err(unsupported(
                                "added column option; use NULL, NOT NULL and DEFAULT",
                            ));
                        }
                    }
                }
                SchemaChange::AddColumn {
                    table: table.clone(),
                    column: db_core::Column {
                        name: ident(&column_def.name),
                        data_type: ddl::column_type(&column_def.data_type, tx)?,
                        nullable,
                    },
                    default,
                }
            }
            AlterTableOperation::DropColumn {
                column_names,
                if_exists: false,
                drop_behavior,
                ..
            } => {
                let [column] = column_names.as_slice() else {
                    return Err(unsupported("DROP COLUMN of several columns"));
                };
                cascade |= matches!(drop_behavior, Some(ast::DropBehavior::Cascade));
                SchemaChange::DropColumn {
                    table: table.clone(),
                    column: ident(column),
                }
            }
            AlterTableOperation::RenameColumn {
                old_column_name,
                new_column_name,
            } => SchemaChange::RenameColumn {
                table: table.clone(),
                column: ident(old_column_name),
                new_name: ident(new_column_name),
            },
            AlterTableOperation::RenameTable {
                table_name: ast::RenameTableNameKind::To(new_name),
            } => SchemaChange::RenameTable {
                table: table.clone(),
                new_name: qualifier_name(new_name)?,
            },
            AlterTableOperation::AlterColumn { column_name, op } => {
                let column = ident(column_name);
                let (data_type, nullable, conversion) = match op {
                    AlterColumnOperation::SetNotNull => (None, Some(false), None),
                    AlterColumnOperation::DropNotNull => (None, Some(true), None),
                    // The parser's dialect has no USING clause, so no conversion can be given
                    // here; the core accepts the change only where it needs none.
                    AlterColumnOperation::SetDataType {
                        data_type,
                        using: None,
                        ..
                    } => (Some(ddl::column_type(data_type, tx)?), None, None),
                    _ => {
                        return Err(unsupported(
                            "column default or generation; defaults are not stored",
                        ));
                    }
                };
                SchemaChange::AlterColumn {
                    table: table.clone(),
                    column,
                    data_type,
                    nullable,
                    conversion,
                }
            }
            _ => {
                return Err(unsupported(
                    "ALTER TABLE action; use ADD COLUMN, DROP COLUMN, RENAME COLUMN, RENAME TO or ALTER COLUMN",
                ));
            }
        });
    }
    let catalog = tx.admin_catalog()?;
    tx.apply_migration(&db_core::SchemaMigration {
        catalog_epoch: catalog.catalog_epoch,
        security_epoch: catalog.security_epoch,
        changes,
        cascade,
    })?;
    Ok(LabeledResult::affected(0))
}

/// GRANT and REVOKE of table privileges for principals in the session's tenant.
///
/// The core has two table privileges: read and write. SELECT is read; INSERT, UPDATE and
/// DELETE are one write privilege and must be named together. The existing policy's row
/// conditions and field denials are kept; only the two flags change.
fn table_privileges(
    tx: &mut Transaction,
    privileges: &ast::Privileges,
    objects: Option<&ast::GrantObjects>,
    grantees: &[ast::Grantee],
    grant: bool,
) -> Result<LabeledResult> {
    let (read, write) = match privileges {
        ast::Privileges::All { .. } => (true, true),
        ast::Privileges::Actions(actions) => {
            let (mut select, mut insert, mut update, mut delete) = (false, false, false, false);
            for action in actions {
                match action {
                    ast::Action::Select { columns: None } => select = true,
                    ast::Action::Insert { columns: None } => insert = true,
                    ast::Action::Update { columns: None } => update = true,
                    ast::Action::Delete => delete = true,
                    _ => {
                        return Err(unsupported(
                            "privilege; use SELECT, INSERT with UPDATE and DELETE, or ALL",
                        ));
                    }
                }
            }
            if insert != update || update != delete {
                return Err(unsupported(
                    "INSERT, UPDATE and DELETE are one write privilege; name all three",
                ));
            }
            (select, insert)
        }
    };
    let Some(ast::GrantObjects::Tables(tables)) = objects else {
        return Err(unsupported("GRANT and REVOKE apply to named tables"));
    };
    let mut principals = Vec::new();
    for grantee in grantees {
        let ast::Grantee {
            grantee_type: ast::GranteesType::None,
            name: Some(ast::GranteeName::ObjectName(name)),
        } = grantee
        else {
            return Err(unsupported(
                "grantee; name a principal, roles are managed natively",
            ));
        };
        principals.push(object_name(name)?);
    }
    let catalog = tx.admin_catalog()?;
    let tenant = tx.tenant().to_owned();
    for table in tables {
        let table = table_name(tx, table)?;
        for principal in &principals {
            let mut policy = catalog
                .grants
                .iter()
                .find(|existing| {
                    &existing.principal == principal
                        && existing.tenant == tenant
                        && existing.resource == table
                })
                .map(|existing| existing.policy.clone())
                .unwrap_or_default();
            if read {
                policy.read = grant;
            }
            if write {
                policy.write = grant;
            }
            tx.grant(principal, &tenant, &table, policy)?;
        }
    }
    Ok(LabeledResult::affected(0))
}

struct Source {
    kind: SourceKind,
    alias: String,
    scope: Scope,
    join: Option<(JoinKind, Option<Expr>)>,
    /// `USING` columns: the merged field, then the field read first and its fallback.
    merged: Vec<(String, String, String)>,
}

enum SourceKind {
    Table(Box<Table>),
    Unnest {
        expression: Expr,
        value_column: String,
        ordinal_column: Option<String>,
    },
    /// A CTE or derived-table result, materialized once under the query budgets.
    Derived(Rc<LabeledResult>),
    /// A LATERAL derived table: run once per row of the sources before it, which it
    /// reads as `preceding`.
    Lateral {
        query: Box<ast::Query>,
        preceding: Scope,
        ctes: Ctes,
    },
}

/// Materialized CTE results visible to a query and its nested queries. Results are shared,
/// never copied per reference, and every relation that stays alive while later parts of
/// the statement run counts against one statement-wide byte budget.
#[derive(Clone, Default)]
struct Ctes {
    results: BTreeMap<String, Rc<LabeledResult>>,
    /// Estimated bytes of materialized relations alive in this and enclosing scopes.
    held: usize,
    /// Row of the enclosing query while one of its correlated subqueries is bound or run.
    outer: Option<Rc<Outer>>,
    /// A recursive CTE's working table and whether the running step has read it.
    watch: Option<(Rc<LabeledResult>, Rc<Cell<bool>>)>,
}

impl Ctes {
    fn hold(&mut self, tx: &Transaction, result: &LabeledResult) -> Result<()> {
        self.held = result
            .relation
            .rows
            .iter()
            .fold(self.held, |bytes, row| bytes.saturating_add(row_bytes(row)));
        if self.held > tx.limits().transaction_bytes {
            return Err(Error::ResourceLimit("SQL materialized relations".into()));
        }
        Ok(())
    }
}

impl Source {
    /// Whether the source is computed from each row to its left, so it can be joined
    /// only as the inner or the optional side.
    fn reads_left(&self) -> bool {
        matches!(
            self.kind,
            SourceKind::Unnest { .. } | SourceKind::Lateral { .. }
        )
    }

    fn table(&self) -> Result<&Table> {
        match &self.kind {
            SourceKind::Table(table) => Ok(table),
            SourceKind::Unnest { .. } | SourceKind::Derived(_) | SourceKind::Lateral { .. } => {
                Err(unsupported("mutations require a canonical table target"))
            }
        }
    }
}

fn table_factor(tx: &Transaction, factor: &TableFactor) -> Result<Source> {
    let TableFactor::Table {
        name,
        alias,
        args: None,
        with_hints,
        version: None,
        with_ordinality: false,
        partitions,
        json_path: None,
        sample: None,
        index_hints,
    } = factor
    else {
        return Err(unsupported("FROM supports ordinary tables only"));
    };
    if !with_hints.is_empty()
        || !partitions.is_empty()
        || !index_hints.is_empty()
        || alias
            .as_ref()
            .is_some_and(|alias| !alias.columns.is_empty() || alias.at.is_some())
    {
        return Err(unsupported("table hints, partitions, or column aliases"));
    }
    let name = table_name(tx, name)?;
    let table = tx.readable_table(&name)?;
    let local = table
        .name
        .rsplit_once('.')
        .map_or(table.name.as_str(), |(_, local)| local);
    let alias = alias
        .as_ref()
        .map_or_else(|| local.to_owned(), |alias| ident(&alias.name));
    if alias.is_empty() || alias.len() > 128 {
        return Err(Error::ResourceLimit("table alias bytes".into()));
    }
    let mut scope = Scope::table(&table, &alias);
    if let TableFactor::Table { alias: None, .. } = factor {
        scope.add_qualifier(&format!("{}.{local}", table.namespace), &alias);
    }
    Ok(Source {
        kind: SourceKind::Table(Box::new(table)),
        alias,
        scope,
        join: None,
        merged: vec![],
    })
}

fn derived_source(alias: String, result: Rc<LabeledResult>) -> Result<Source> {
    if alias.is_empty() || alias.len() > 128 {
        return Err(Error::ResourceLimit("table alias bytes".into()));
    }
    Ok(Source {
        scope: Scope::derived(&alias, result.columns.iter().cloned()),
        kind: SourceKind::Derived(result),
        alias,
        join: None,
        merged: vec![],
    })
}

/// An unqualified plain table reference that names a visible CTE.
fn cte_reference(factor: &TableFactor, ctes: &Ctes) -> Option<(String, Rc<LabeledResult>)> {
    let TableFactor::Table {
        name,
        alias,
        args: None,
        with_hints,
        version: None,
        with_ordinality: false,
        partitions,
        json_path: None,
        sample: None,
        index_hints,
    } = factor
    else {
        return None;
    };
    let [ast::ObjectNamePart::Identifier(name)] = name.0.as_slice() else {
        return None;
    };
    if !with_hints.is_empty()
        || !partitions.is_empty()
        || !index_hints.is_empty()
        || alias
            .as_ref()
            .is_some_and(|alias| !alias.columns.is_empty() || alias.at.is_some())
    {
        return None;
    }
    let name = ident(name);
    let result = ctes.results.get(&name)?.clone();
    if let Some((watched, used)) = &ctes.watch
        && Rc::ptr_eq(watched, &result)
    {
        used.set(true);
    }
    Some((
        alias.as_ref().map_or(name, |alias| ident(&alias.name)),
        result,
    ))
}

fn query_factor(
    tx: &mut Transaction,
    factor: &TableFactor,
    preceding: &Scope,
    params: &[Datum],
    ctes: &mut Ctes,
    explain: bool,
) -> Result<Source> {
    if let Some((alias, result)) = cte_reference(factor, ctes) {
        return derived_source(alias, result);
    }
    if let TableFactor::Derived {
        lateral: false,
        subquery,
        alias: Some(alias),
        sample: None,
    } = factor
    {
        if explain || !alias.columns.is_empty() || alias.at.is_some() {
            return Err(unsupported(
                "EXPLAIN of derived tables, or derived-table column aliases",
            ));
        }
        let result = select_with(tx, subquery, params, false, ctes)?;
        // This relation stays alive while the remaining sources are materialized.
        ctes.hold(tx, &result)?;
        return derived_source(ident(&alias.name), Rc::new(result));
    }
    if let TableFactor::Derived {
        lateral: true,
        subquery,
        alias: Some(alias),
        sample: None,
    } = factor
    {
        if explain || !alias.columns.is_empty() || alias.at.is_some() {
            return Err(unsupported(
                "EXPLAIN of derived tables, or derived-table column aliases",
            ));
        }
        // Bind without executing to learn the columns and report unknown names now.
        let mut probing = ctes.clone();
        probing.outer = Some(Rc::new(Outer {
            scope: preceding.clone(),
            base: params.len(),
            probe: true,
            used: Cell::new(false),
            fields: Default::default(),
            parent: ctes.outer.clone(),
        }));
        let shape = select_with(tx, subquery, params, false, &probing)?;
        let alias = ident(&alias.name);
        if alias.is_empty() || alias.len() > 128 {
            return Err(Error::ResourceLimit("table alias bytes".into()));
        }
        return Ok(Source {
            scope: Scope::derived(&alias, shape.columns.iter().cloned()),
            kind: SourceKind::Lateral {
                query: subquery.clone(),
                preceding: preceding.clone(),
                ctes: ctes.clone(),
            },
            alias,
            join: None,
            merged: vec![],
        });
    }
    let TableFactor::UNNEST {
        alias,
        array_exprs,
        with_offset,
        with_offset_alias,
        with_ordinality,
    } = factor
    else {
        return table_factor(tx, factor);
    };
    if *with_offset || with_offset_alias.is_some() || array_exprs.len() != 1 {
        return Err(unsupported(
            "UNNEST supports one array and optional WITH ORDINALITY",
        ));
    }
    let alias = alias
        .as_ref()
        .ok_or_else(|| unsupported("UNNEST requires an alias"))?;
    if alias.at.is_some()
        || alias
            .columns
            .iter()
            .any(|column| column.data_type.is_some())
        || alias.columns.len() > if *with_ordinality { 2 } else { 1 }
    {
        return Err(unsupported("UNNEST alias columns"));
    }
    let alias_name = ident(&alias.name);
    let value_column = alias
        .columns
        .first()
        .map_or_else(|| "value".into(), |column| ident(&column.name));
    let ordinal_column = with_ordinality.then(|| {
        alias
            .columns
            .get(1)
            .map_or_else(|| "ordinality".into(), |column| ident(&column.name))
    });
    if alias_name.is_empty()
        || alias_name.len() > 128
        || value_column.is_empty()
        || value_column.len() > 128
        || ordinal_column
            .as_ref()
            .is_some_and(|column| column.is_empty() || column.len() > 128)
    {
        return Err(Error::ResourceLimit("UNNEST alias bytes".into()));
    }
    if ordinal_column.as_ref() == Some(&value_column) {
        return Err(Error::Validation("duplicate UNNEST column alias".into()));
    }
    let scope = Scope::derived(
        &alias_name,
        std::iter::once(value_column.clone()).chain(ordinal_column.iter().cloned()),
    );
    let expression = Binder::new(preceding, Some(tx), params).bind(&array_exprs[0])?;
    Ok(Source {
        kind: SourceKind::Unnest {
            expression,
            value_column,
            ordinal_column,
        },
        alias: alias_name,
        scope,
        join: None,
        merged: vec![],
    })
}

fn sources(
    tx: &mut Transaction,
    from: &[ast::TableWithJoins],
    params: &[Datum],
    ctes: &Ctes,
    explain: bool,
) -> Result<(Vec<Source>, Scope)> {
    let ctes = &mut ctes.clone();
    let mut sources: Vec<Source> = Vec::new();
    let mut scope = Scope::default();
    for from in from {
        let mut source = query_factor(tx, &from.relation, &scope, params, ctes, explain)?;
        if sources
            .iter()
            .any(|previous| previous.alias == source.alias)
        {
            return Err(Error::Validation("duplicate table alias".into()));
        }
        if !sources.is_empty() {
            source.join = Some((JoinKind::Inner, None));
        }
        scope = scope.merge(&source.scope)?;
        sources.push(source);
        for join in &from.joins {
            if join.global {
                return Err(unsupported("GLOBAL JOIN"));
            }
            let mut source = query_factor(tx, &join.relation, &scope, params, ctes, explain)?;
            if sources
                .iter()
                .any(|previous| previous.alias == source.alias)
            {
                return Err(Error::Validation("duplicate table alias".into()));
            }
            let next_scope = scope.merge(&source.scope)?;
            let (kind, constraint) = match &join.join_operator {
                JoinOperator::Join(c) | JoinOperator::Inner(c) | JoinOperator::CrossJoin(c) => {
                    (JoinKind::Inner, c)
                }
                JoinOperator::Left(c) | JoinOperator::LeftOuter(c) => (JoinKind::Left, c),
                // UNNEST and LATERAL read the rows to their left, so they cannot be the
                // kept side.
                JoinOperator::Right(c) | JoinOperator::RightOuter(c) if !source.reads_left() => {
                    (JoinKind::Right, c)
                }
                JoinOperator::FullOuter(c) if !source.reads_left() => (JoinKind::Full, c),
                _ => {
                    return Err(unsupported(
                        "only INNER, LEFT, RIGHT, FULL and CROSS joins; RIGHT and FULL not onto UNNEST or LATERAL",
                    ));
                }
            };
            let mut next_scope = next_scope;
            let condition = match constraint {
                JoinConstraint::None if kind == JoinKind::Inner => None,
                JoinConstraint::On(expr) => {
                    Some(Binder::new(&next_scope, Some(tx), params).bind(expr)?)
                }
                JoinConstraint::Using(_) | JoinConstraint::Natural => {
                    // NATURAL is USING over every column name the two sides share.
                    let columns = match constraint {
                        JoinConstraint::Using(names) => names
                            .iter()
                            .map(qualifier_name)
                            .collect::<Result<Vec<_>>>()?,
                        _ => {
                            let right: BTreeSet<&str> = source.scope.unqualified().collect();
                            scope
                                .unqualified()
                                .filter(|name| right.contains(name))
                                .map(str::to_owned)
                                .collect()
                        }
                    };
                    if columns.len() > 16 {
                        return Err(Error::ResourceLimit("USING columns".into()));
                    }
                    let mut condition = None;
                    for column in columns {
                        if column.contains('.') {
                            return Err(Error::Validation(
                                "USING takes unqualified column names".into(),
                            ));
                        }
                        if source.merged.iter().any(|(merged, ..)| *merged == column) {
                            return Err(Error::Validation("duplicate USING column".into()));
                        }
                        // Each side must have exactly one such column, readable by the caller.
                        let left = scope.resolve(&column, Some(tx))?;
                        let right = source.scope.resolve(&column, Some(tx))?;
                        let equal = Expr::Binary {
                            left: Box::new(Expr::Column(left.clone())),
                            op: BinaryOp::Eq,
                            right: Box::new(Expr::Column(right.clone())),
                        };
                        condition = Some(match condition {
                            None => equal,
                            Some(previous) => Expr::Binary {
                                left: Box::new(previous),
                                op: BinaryOp::And,
                                right: Box::new(equal),
                            },
                        });
                        next_scope.merge_using(&column, [&left, &right]);
                        // The merged value comes from the side whose rows are all kept.
                        source.merged.push(if kind == JoinKind::Right {
                            (column, right, left)
                        } else {
                            (column, left, right)
                        });
                    }
                    condition
                }
                _ => {
                    return Err(unsupported("join requires ON, USING or NATURAL"));
                }
            };
            source.join = Some((kind, condition));
            scope = next_scope;
            sources.push(source);
        }
    }
    Ok((sources, scope))
}

/// Exact access chosen for a single-table SELECT instead of a full scan.
// One value exists per statement, so the wide range variant is not worth boxing.
#[allow(clippy::large_enum_variant)]
enum Access {
    Primary(Key),
    /// One primary-key lookup per listed key (`IN`), in primary-key order.
    PrimaryAny(Vec<Key>),
    /// One ordered-index lookup per listed key (`IN`).
    IndexAny {
        name: String,
        keys: Vec<Key>,
    },
    PrimaryRange {
        lower: Option<(Key, bool)>,
        upper: Option<(Key, bool)>,
    },
    Index {
        name: String,
        key: Key,
    },
    /// Equality on a leading part of an ordered index, then optional bounds
    /// (`true` = inclusive) on its next column.
    Range {
        name: String,
        prefix: Key,
        lower: Option<(Value, bool)>,
        upper: Option<(Value, bool)>,
    },
}

fn conjuncts<'a>(expression: &'a Expr, out: &mut Vec<&'a Expr>) {
    if let Expr::Binary {
        left,
        op: BinaryOp::And,
        right,
    } = expression
    {
        conjuncts(left, out);
        conjuncts(right, out);
    } else {
        out.push(expression);
    }
}

/// A literal or durable parameter whose type matches the column exactly, so comparing it
/// with any stored value of that column cannot raise an error.
fn exact_constant<'a>(
    table: &Table,
    column: &str,
    value: &'a Expr,
    params: &'a [Datum],
    ordering: bool,
) -> Option<&'a Value> {
    let value = match value {
        Expr::Literal(value) => value,
        Expr::Param(index) => {
            let value = params.get(*index)?;
            if value.provenance() != Provenance::Durable {
                return None;
            }
            value.value()
        }
        _ => return None,
    };
    let data_type = &table.columns.iter().find(|c| c.name == column)?.data_type;
    exact_value(data_type, value, ordering).then_some(value)
}

/// Whether `value` has exactly the column's type, so encoded key identity agrees with
/// equality; mixed numeric scales use the scan.
fn exact_value(data_type: &DataType, value: &Value, ordering: bool) -> bool {
    data_type.holds_exactly(value, ordering)
}

/// Chooses a primary-key or ordered-index lookup for a conjunction of column comparisons.
///
/// AND evaluates both operands, so a scan evaluates every conjunct on every row. A lookup
/// skips rows; it is used only when no conjunct can raise an error on any row, otherwise
/// the lookup could hide an error the reference scan reports. The complete predicate is
/// still rechecked on the rows the lookup returns.
///
/// `covered` is set when an exact lookup was chosen and its key states the whole predicate,
/// so the recheck would evaluate to true on every returned row.
///
/// `others` are the tables joined after `source`. A comparison of one of their columns with
/// a constant cannot fail either; it narrows nothing here and is rechecked after the join.
fn access_path(
    source: &Source,
    predicate: Option<&Expr>,
    params: &[Datum],
    others: &[Source],
    covered: &mut bool,
) -> Option<Access> {
    let table = source.table().ok()?;
    let mut parts = Vec::new();
    conjuncts(predicate?, &mut parts);
    // Whether any conjunct asks for more than the equalities and `IN` list a lookup key is
    // built from. With none, every row the lookup returns already satisfies the predicate.
    let mut residual = false;
    let foreign = |expression: &Expr| -> Option<(&Table, &str)> {
        let Expr::Column(name) = expression else {
            return None;
        };
        others.iter().find_map(|other| {
            let table = other.table().ok()?;
            let column = name.strip_prefix(&other.alias)?.strip_prefix('.')?;
            let column = &table.columns.iter().find(|c| c.name == column)?.name;
            Some((table, column.as_str()))
        })
    };
    // First `IN` list (an OR of equalities on one column); later ones are only rechecked.
    let mut members: Option<(String, Vec<Value>)> = None;
    let local = |expression: &Expr| match expression {
        Expr::Column(name) => name
            .strip_prefix(&source.alias)
            .and_then(|rest| rest.strip_prefix('.'))
            .filter(|column| table.columns.iter().any(|c| c.name == *column))
            .map(str::to_owned),
        _ => None,
    };
    let mut equalities: BTreeMap<String, Value> = BTreeMap::new();
    // First lower and upper bound per column; further bounds are rechecked as filters.
    let mut lowers: BTreeMap<String, (Value, bool)> = BTreeMap::new();
    let mut uppers: BTreeMap<String, (Value, bool)> = BTreeMap::new();
    for part in parts {
        match part {
            Expr::Binary { left, op, right } => {
                let ordering = match op {
                    BinaryOp::Eq | BinaryOp::Ne => false,
                    BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => true,
                    BinaryOp::Or => {
                        let mut leaves = Vec::new();
                        disjuncts(part, &mut leaves);
                        let mut column = None;
                        let mut values = Vec::new();
                        for leaf in leaves {
                            let Expr::Binary {
                                left,
                                op: BinaryOp::Eq,
                                right,
                            } = leaf
                            else {
                                return None;
                            };
                            let (name, value) = match (local(left), local(right)) {
                                (Some(name), None) => (name, right),
                                (None, Some(name)) => (name, left),
                                _ => return None,
                            };
                            let value = exact_constant(table, &name, value, params, false)?;
                            if column.get_or_insert_with(|| name.clone()) != &name {
                                return None;
                            }
                            values.push(value.clone());
                        }
                        residual |= members.is_some();
                        members.get_or_insert((column?, values));
                        continue;
                    }
                    _ => return None,
                };
                // `flipped`: the constant is on the left, so the comparison reads backwards.
                let (column, value, flipped) = match (local(left), local(right)) {
                    (Some(column), None) => {
                        let value = exact_constant(table, &column, right, params, ordering)?;
                        (column, value, false)
                    }
                    (None, Some(column)) => {
                        let value = exact_constant(table, &column, left, params, ordering)?;
                        (column, value, true)
                    }
                    _ => {
                        let (other, value) = match (foreign(left), foreign(right)) {
                            (Some(other), None) => (other, right),
                            (None, Some(other)) => (other, left),
                            _ => return None,
                        };
                        exact_constant(other.0, other.1, value, params, ordering)?;
                        residual = true;
                        continue;
                    }
                };
                match (op, flipped) {
                    (BinaryOp::Eq, _) if !equalities.contains_key(&column) => {
                        equalities.insert(column, value.clone());
                        continue;
                    }
                    (BinaryOp::Eq, _) => {}
                    (BinaryOp::Gt, false) | (BinaryOp::Lt, true) => {
                        lowers.entry(column).or_insert((value.clone(), false));
                    }
                    (BinaryOp::Ge, false) | (BinaryOp::Le, true) => {
                        lowers.entry(column).or_insert((value.clone(), true));
                    }
                    (BinaryOp::Lt, false) | (BinaryOp::Gt, true) => {
                        uppers.entry(column).or_insert((value.clone(), false));
                    }
                    (BinaryOp::Le, false) | (BinaryOp::Ge, true) => {
                        uppers.entry(column).or_insert((value.clone(), true));
                    }
                    _ => {}
                }
                residual = true;
            }
            Expr::IsNull(inner) => {
                residual = true;
                if local(inner).is_none() {
                    foreign(inner)?;
                }
            }
            Expr::Not(inner) => {
                let Expr::IsNull(inner) = inner.as_ref() else {
                    return None;
                };
                residual = true;
                if local(inner).is_none() {
                    foreign(inner)?;
                }
            }
            _ => return None,
        }
    }
    let covers = |columns: &[String]| {
        !residual
            && equalities.keys().all(|column| columns.contains(column))
            && members.as_ref().is_none_or(|(column, _)| {
                columns.contains(column) && !equalities.contains_key(column)
            })
    };
    // Every key the equalities allow for `columns`: one, or one per `IN` value when exactly
    // the `IN` column is not fixed by an equality.
    let keys = |columns: &[String]| -> Option<Vec<Key>> {
        let mut keys = vec![Key::new()];
        for column in columns {
            if let Some(value) = equalities.get(column) {
                keys.iter_mut().for_each(|key| key.push(value.clone()));
            } else if let Some((member, values)) = &members
                && member == column
                && keys.len() == 1
            {
                keys = values
                    .iter()
                    .map(|value| {
                        let mut key = keys[0].clone();
                        key.push(value.clone());
                        key
                    })
                    .collect();
            } else {
                return None;
            }
        }
        distinct_keys(keys)
    };
    if let Some(mut keys) = keys(&table.primary_key) {
        *covered = covers(&table.primary_key);
        return Some(if keys.len() == 1 {
            Access::Primary(keys.remove(0))
        } else {
            Access::PrimaryAny(keys)
        });
    }
    let primary_range = || {
        if table.primary_key.len() == 1 {
            let column = &table.primary_key[0];
            if table.columns.iter().any(|c| {
                &c.name == column
                    && matches!(
                        c.data_type,
                        DataType::Int | DataType::Text | DataType::Timestamp
                    )
            }) {
                let lower = lowers.get(column).map(|(v, b)| (vec![v.clone()], *b));
                let upper = uppers.get(column).map(|(v, b)| (vec![v.clone()], *b));
                if lower.is_some() || upper.is_some() {
                    return Some(Access::PrimaryRange { lower, upper });
                }
            }
        }
        None
    };
    let ready = || {
        table
            .indexes
            .iter()
            .filter(|index| index.state == IndexState::Ready && !index.columns.is_empty())
    };
    // A unique index returns at most one row; prefer it, then the widest key.
    if let Some((index, mut keys)) = ready()
        .filter_map(|index| Some((index, keys(&index.columns)?)))
        .max_by_key(|(index, keys)| (index.unique, keys[0].len()))
    {
        let name = index.name.clone();
        *covered = covers(&index.columns);
        return Some(if keys.len() == 1 {
            Access::Index {
                name,
                key: keys.remove(0),
            }
        } else {
            Access::IndexAny { name, keys }
        });
    }
    // Otherwise the longest equality prefix of an index, narrowed by bounds on the column
    // after it. Something must narrow: a prefix, or at least one bound.
    ready()
        .filter_map(|index| {
            let prefix: Key = index
                .columns
                .iter()
                .map_while(|column| equalities.get(column).cloned())
                .collect();
            let next = index.columns.get(prefix.len())?;
            let (lower, upper) = (lowers.get(next).cloned(), uppers.get(next).cloned());
            let bounds = usize::from(lower.is_some()) + usize::from(upper.is_some());
            // A row with NULL in any index column has no index entry. Equalities and
            // bounds force their columns non-null; every other index column must be
            // declared NOT NULL or the index would hide rows the scan returns.
            let forced = prefix.len() + usize::from(bounds > 0);
            let may_be_null = |column: &String| {
                table
                    .columns
                    .iter()
                    .find(|c| &c.name == column)
                    .is_none_or(|c| c.nullable)
            };
            if index.columns[forced..].iter().any(may_be_null) {
                return None;
            }
            (prefix.len() + bounds > 0).then_some((index, prefix, lower, upper, bounds))
        })
        .max_by_key(|(_, prefix, _, _, bounds)| (prefix.len(), *bounds))
        .map(|(index, prefix, lower, upper, _)| Access::Range {
            name: index.name.clone(),
            prefix,
            lower,
            upper,
        })
        .or_else(primary_range)
}

fn disjuncts<'a>(expression: &'a Expr, out: &mut Vec<&'a Expr>) {
    if let Expr::Binary {
        left,
        op: BinaryOp::Or,
        right,
    } = expression
    {
        disjuncts(left, out);
        disjuncts(right, out);
    } else {
        out.push(expression);
    }
}

/// Keys in encoded order without repeats, so lookups return each row once and in the order
/// a primary-key scan would. Exact-typed values are equal exactly when their encodings are.
fn distinct_keys(keys: Vec<Key>) -> Option<Vec<Key>> {
    let mut encoded = keys
        .into_iter()
        .map(|key| Some((db_core::encode_key(&key).ok()?, key)))
        .collect::<Option<Vec<_>>>()?;
    encoded.sort_by(|a, b| a.0.cmp(&b.0));
    encoded.dedup_by(|a, b| a.0 == b.0);
    Some(encoded.into_iter().map(|(_, key)| key).collect())
}

/// The source whose column `part` compares with constants in a way that cannot raise an
/// error on any row: a comparison with a constant of the column's exact type, an OR of such
/// equalities on one table, or a NULL test.
fn constant_filter(part: &Expr, sources: &[Source], params: &[Datum]) -> Option<usize> {
    let column = |expression: &Expr| -> Option<(usize, &Table, &str)> {
        let Expr::Column(name) = expression else {
            return None;
        };
        sources.iter().enumerate().find_map(|(position, source)| {
            let table = source.table().ok()?;
            let column = name.strip_prefix(&source.alias)?.strip_prefix('.')?;
            let column = &table.columns.iter().find(|c| c.name == column)?.name;
            Some((position, table, column.as_str()))
        })
    };
    match part {
        Expr::Binary { left, op, right } => {
            let ordering = match op {
                BinaryOp::Eq | BinaryOp::Ne => false,
                BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => true,
                BinaryOp::Or => {
                    let mut leaves = Vec::new();
                    disjuncts(part, &mut leaves);
                    let mut owners = leaves.into_iter().map(|leaf| {
                        matches!(
                            leaf,
                            Expr::Binary {
                                op: BinaryOp::Eq,
                                ..
                            }
                        )
                        .then(|| constant_filter(leaf, sources, params))
                        .flatten()
                    });
                    let owner = owners.next()??;
                    return owners.all(|other| other == Some(owner)).then_some(owner);
                }
                _ => return None,
            };
            let ((position, table, name), value) = match (column(left), column(right)) {
                (Some(found), None) => (found, right),
                (None, Some(found)) => (found, left),
                _ => return None,
            };
            exact_constant(table, name, value, params, ordering)?;
            Some(position)
        }
        Expr::IsNull(inner) => column(inner).map(|found| found.0),
        Expr::Not(inner) => match inner.as_ref() {
            Expr::IsNull(inner) => column(inner).map(|found| found.0),
            _ => None,
        },
        _ => None,
    }
}

/// Per source, the WHERE conjuncts that read only that table and can be applied to its rows
/// before it is joined.
///
/// Nothing is pushed unless no join condition and no conjunct can raise an error, because
/// dropping a row early also drops every evaluation the reference plan runs on its joined
/// rows. A filter moves below an inner join, or onto the first table, whose rows every
/// later join preserves or drops whole. It never moves onto the padded side of an outer
/// join, where `IS NULL` would then accept rows the join only padded. The complete
/// predicate is still rechecked after the joins.
fn pushed_filters(
    sources: &[Source],
    predicate: Option<&Expr>,
    params: &[Datum],
) -> Vec<Option<Expr>> {
    let mut pushed = vec![None; sources.len()];
    let Some(predicate) = predicate.filter(|_| sources.len() > 1 && joins_cannot_fail(sources))
    else {
        return pushed;
    };
    let mut parts = Vec::new();
    conjuncts(predicate, &mut parts);
    let Some(owners) = parts
        .iter()
        .map(|part| constant_filter(part, sources, params))
        .collect::<Option<Vec<_>>>()
    else {
        return pushed;
    };
    for (part, owner) in parts.into_iter().zip(owners) {
        if owner == 0 || matches!(sources[owner].join, Some((JoinKind::Inner, _))) {
            pushed[owner] = Some(match pushed[owner].take() {
                None => part.clone(),
                Some(earlier) => Expr::Binary {
                    left: Box::new(earlier),
                    op: BinaryOp::And,
                    right: Box::new(part.clone()),
                },
            });
        }
    }
    pushed
}

/// Whether every table after the first joins by one equality on columns of one non-float
/// type. Such a join condition cannot fail, so narrowing a table by its own comparisons
/// hides no error the unnarrowed join would report.
fn joins_cannot_fail(sources: &[Source]) -> bool {
    let Some((first, rest)) = sources.split_first() else {
        return false;
    };
    if first.table().is_err() || first.join.is_some() || !first.merged.is_empty() {
        return false;
    }
    let mut left_fields = first.scope.fields.clone();
    rest.iter().all(|source| {
        let Some((outer, inner)) = join::equality_path(source, &left_fields) else {
            return false;
        };
        let column_type = |source: &Source, name: &str| {
            source
                .table()
                .ok()?
                .columns
                .iter()
                .find(|c| name == c.name || name == format!("{}.{}", source.alias, c.name))
                .map(|c| c.data_type.clone())
        };
        let inner_type = column_type(source, inner);
        let outer_type = sources.iter().find_map(|s| {
            outer
                .strip_prefix(&s.alias)
                .filter(|rest| rest.starts_with('.'))
                .and_then(|_| column_type(s, outer))
        });
        left_fields.extend(source.scope.fields.iter().cloned());
        source.merged.is_empty()
            && inner_type.is_some()
            && inner_type == outer_type
            && inner_type != Some(DataType::Float)
    })
}

/// Rows for each key of an `IN` list, fetched by `lookup`.
fn lookup_each(
    tx: &mut Transaction,
    keys: &[Key],
    mut lookup: impl FnMut(&mut Transaction, &Key) -> Result<Relation>,
) -> Result<Relation> {
    let mut result: Option<Relation> = None;
    for key in keys {
        let found = lookup(tx, key)?;
        match &mut result {
            None => result = Some(found),
            Some(result) => {
                result.provenance = result.provenance.union(found.provenance);
                result.rows.extend(found.rows);
                if result.rows.len() > tx.limits().rows {
                    return Err(Error::ResourceLimit("scan rows".into()));
                }
            }
        }
    }
    result.ok_or(Error::Corruption)
}

fn load_sources(
    tx: &mut Transaction,
    sources: &[Source],
    params: &[Datum],
    access: Option<&Access>,
    fields: Option<&BTreeSet<String>>,
    pushed: &[Option<Expr>],
) -> Result<Relation> {
    let mut result = singleton([], Provenance::Durable);
    let mut left_fields = Vec::new();
    for (position, source) in sources.iter().enumerate() {
        // The access path narrows the first table; later ones are probed or scanned.
        let access = access.filter(|_| position == 0);
        if let SourceKind::Unnest { .. } = &source.kind {
            result = expand_array(tx, result, source, params)?;
            left_fields.extend(source.scope.fields.iter().cloned());
            merge_using(tx, &mut result, source, &mut left_fields)?;
            continue;
        }
        if let SourceKind::Lateral { .. } = &source.kind {
            result = expand_lateral(tx, result, source, params)?;
            left_fields.extend(source.scope.fields.iter().cloned());
            merge_using(tx, &mut result, source, &mut left_fields)?;
            continue;
        }
        let mut right = if let SourceKind::Derived(result) = &source.kind {
            // One transient copy, renamed below; charged like the scan it replaces.
            tx.charge(result.relation.rows.len() as u64)?;
            result.relation.clone()
        } else if access.is_none()
            && let Some(rows) = join::index_probe(tx, source, &result, &left_fields)?
        {
            rows
        } else {
            let table = &source.table()?.name;
            match access {
                Some(Access::Primary(key)) => {
                    tx.lookup_primary_any(table, std::slice::from_ref(key), fields)?
                }
                Some(Access::PrimaryAny(keys)) => tx.lookup_primary_any(table, keys, fields)?,
                Some(Access::IndexAny { name, keys }) => {
                    let mut found =
                        lookup_each(tx, keys, |tx, key| tx.lookup_index(table, name, key))?;
                    // Scan order is primary-key order; restore it when the key is readable.
                    let primary = &source.table()?.primary_key;
                    let order = found
                        .rows
                        .iter()
                        .map(|row| {
                            let key = primary
                                .iter()
                                .map(|column| row.fields.get(column).map(|v| v.value().clone()))
                                .collect::<Option<Key>>()?;
                            db_core::encode_key(&key).ok()
                        })
                        .collect::<Option<Vec<_>>>();
                    if let Some(order) = order {
                        tx.charge(order.len() as u64)?;
                        let mut rows: Vec<_> = order.into_iter().zip(found.rows).collect();
                        rows.sort_by(|a, b| a.0.cmp(&b.0));
                        found.rows = rows.into_iter().map(|(_, row)| row).collect();
                    }
                    found
                }
                Some(Access::PrimaryRange { lower, upper }) => {
                    let mut rows = Vec::new();
                    let mut bytes = 0;
                    let provenance = tx.visit_rows(
                        table,
                        fields,
                        lower.as_ref().map(|(k, b)| (k, *b)),
                        upper.as_ref().map(|(k, b)| (k, *b)),
                        |tx, row| {
                            push_row(tx, &mut rows, row, &mut bytes)?;
                            Ok(true)
                        },
                    )?;
                    Relation { rows, provenance }
                }
                Some(Access::Index { name, key }) => {
                    tx.lookup_index_projected(table, name, key, fields)?
                }
                Some(Access::Range {
                    name,
                    prefix,
                    lower,
                    upper,
                }) => tx.range_index(
                    table,
                    name,
                    prefix,
                    lower.as_ref().map(|(value, inclusive)| (value, *inclusive)),
                    upper.as_ref().map(|(value, inclusive)| (value, *inclusive)),
                )?,
                // A scan that knows which columns the query names leaves the others out.
                None if fields.is_some() => {
                    let mut rows = Vec::new();
                    let mut bytes = 0;
                    let provenance = tx.visit_rows(table, fields, None, None, |tx, row| {
                        push_row(tx, &mut rows, row, &mut bytes)?;
                        Ok(true)
                    })?;
                    Relation { rows, provenance }
                }
                None => tx.scan(table)?,
            }
        };
        for row in &mut right.rows {
            row.fields = std::mem::take(&mut row.fields)
                .into_iter()
                .map(|(name, value)| (format!("{}.{}", source.alias, name), value))
                .collect();
        }
        // ponytail: a pushed filter narrows the rows already read; a later table is still
        // probed or scanned. Choose an index by the filter if those scans start to matter.
        if let Some(filter) = pushed.get(position).and_then(Option::as_ref) {
            let table = &source.table()?.name;
            let mut named = BTreeSet::new();
            columns(filter, &mut named);
            let prefix = format!("{}.", source.alias);
            // A field the caller may not read is left to the recheck, which reports it.
            if named.iter().all(|name| {
                name.strip_prefix(&prefix)
                    .is_some_and(|column| tx.check_field(table, column).is_ok())
            }) {
                let mut retained = Vec::new();
                for row in std::mem::take(&mut right.rows) {
                    let allowed = tx.evaluate(filter, &row, params)?;
                    right.provenance = right.provenance.union(allowed.provenance());
                    if allowed.value().as_bool()? {
                        retained.push(row);
                    }
                }
                right.rows = retained;
            }
        }
        if position == 0 && source.join.is_none() {
            // Joining the first table to the empty seed row only relabels its rows.
            for row in &mut right.rows {
                row.provenance = row.provenance.union(right.provenance);
            }
            result = right;
            left_fields.extend(source.scope.fields.iter().cloned());
            continue;
        }
        let (kind, condition) = source
            .join
            .as_ref()
            .map_or((JoinKind::Inner, None), |(kind, expr)| {
                (*kind, expr.as_ref())
            });
        result = Join {
            kind,
            condition,
            left_fields: &left_fields,
            right_fields: &source.scope.fields,
        }
        .execute(tx, result, right, params)?;
        left_fields.extend(source.scope.fields.iter().cloned());
        merge_using(tx, &mut result, source, &mut left_fields)?;
    }
    Ok(result)
}

/// Adds the merged column of each `USING` name of `source` to every joined row.
fn merge_using(
    tx: &mut Transaction,
    result: &mut Relation,
    source: &Source,
    left_fields: &mut Vec<String>,
) -> Result<()> {
    let mut bytes = 0usize;
    for (name, first, fallback) in &source.merged {
        for row in &mut result.rows {
            tx.charge(1)?;
            let value = row.fields.get(first).ok_or(Error::Corruption)?;
            let value = if *value.value() == Value::Null {
                // Only an outer join leaves the first side NULL where the other is not.
                let other = row.fields.get(fallback).ok_or(Error::Corruption)?;
                Datum::derived(
                    other.value().clone(),
                    [value.provenance(), other.provenance()],
                )
            } else {
                value.clone()
            };
            bytes = bytes.saturating_add(value_bytes(value.value()));
            if bytes > tx.limits().transaction_bytes {
                return Err(Error::ResourceLimit("SQL join memory".into()));
            }
            row.fields.insert(name.clone(), value);
        }
        if !left_fields.contains(name) {
            left_fields.push(name.clone());
        }
    }
    Ok(())
}

/// Joins each row with the rows its LATERAL subquery returns for it.
// ponytail: one execution per left row, like a correlated subquery; no decorrelation.
fn expand_lateral(
    tx: &mut Transaction,
    source: Relation,
    lateral: &Source,
    params: &[Datum],
) -> Result<Relation> {
    let SourceKind::Lateral {
        query,
        preceding,
        ctes,
    } = &lateral.kind
    else {
        return Err(unsupported("lateral source"));
    };
    let (left_join, condition) = lateral
        .join
        .as_ref()
        .map_or((false, None), |(kind, condition)| {
            (*kind == JoinKind::Left, condition.as_ref())
        });
    // A field the caller may not read is never handed to the subquery.
    let readable: Vec<bool> = preceding
        .fields
        .iter()
        .map(|field| preceding.resolve(field, Some(tx)).is_ok())
        .collect();
    let mut inner = ctes.clone();
    inner.outer = Some(Rc::new(Outer {
        scope: preceding.clone(),
        base: params.len(),
        probe: false,
        used: Cell::new(false),
        fields: Default::default(),
        parent: ctes.outer.clone(),
    }));
    let mut provenance = source.provenance;
    let mut rows = Vec::new();
    let mut bytes = 0usize;
    for left in source.rows {
        tx.charge(1)?;
        let mut extended = params.to_vec();
        for (field, readable) in preceding.fields.iter().zip(&readable) {
            extended.push(match left.fields.get(field) {
                Some(value) if *readable => {
                    Datum::derived(value.value().clone(), [value.provenance(), left.provenance])
                }
                _ => Datum::input(Value::Null),
            });
        }
        let found = select_with(tx, query, &extended, false, &inner)?;
        let mut membership = source
            .provenance
            .union(left.provenance)
            .union(found.relation.provenance);
        for row in &found.relation.rows {
            membership = membership.union(row.provenance);
        }
        provenance = provenance.union(membership);
        // How many rows the subquery returned decides how many this row becomes.
        tx.observe_control(membership);
        let mut matched = false;
        for found_row in found.relation.rows {
            tx.charge(1)?;
            let mut row = left.clone();
            row.provenance = membership;
            for column in &found.columns {
                let value = found_row
                    .fields
                    .get(column)
                    .ok_or_else(|| Error::Validation("missing projected field".into()))?;
                row.fields.insert(
                    format!("{}.{column}", lateral.alias),
                    Datum::derived(value.value().clone(), [value.provenance(), membership]),
                );
            }
            if let Some(condition) = condition {
                let allowed = tx.evaluate(condition, &row, params)?;
                provenance = provenance.union(allowed.provenance());
                membership = membership.union(allowed.provenance());
                tx.observe_control(allowed.provenance());
                if !allowed.value().as_bool()? {
                    continue;
                }
                row.provenance = row.provenance.union(allowed.provenance());
            }
            matched = true;
            push_row(tx, &mut rows, row, &mut bytes)?;
        }
        if left_join && !matched {
            let mut row = left;
            row.provenance = membership;
            for field in &lateral.scope.fields {
                row.fields
                    .insert(field.clone(), Datum::derived(Value::Null, [membership]));
            }
            push_row(tx, &mut rows, row, &mut bytes)?;
        }
    }
    Ok(Relation { rows, provenance })
}

fn expand_array(
    tx: &mut Transaction,
    source: Relation,
    expansion: &Source,
    params: &[Datum],
) -> Result<Relation> {
    let SourceKind::Unnest {
        expression,
        value_column,
        ordinal_column,
    } = &expansion.kind
    else {
        return Err(unsupported("array expansion source"));
    };
    let (left_join, condition) = expansion
        .join
        .as_ref()
        .map_or((false, None), |(left, condition)| {
            (*left == JoinKind::Left, condition.as_ref())
        });
    let mut provenance = source.provenance;
    let mut rows = Vec::new();
    let mut bytes = 0usize;
    for left in source.rows {
        tx.charge(1)?;
        let input = tx.evaluate(expression, &left, params)?;
        let mut membership = source
            .provenance
            .union(left.provenance)
            .union(input.provenance());
        provenance = provenance.union(membership);
        // Array length and even a zero-iteration loop are observable control inputs.
        tx.observe_control(membership);
        let length = match input.value() {
            Value::Null => 0,
            Value::Array(values) => values.len(),
            Value::Json(serde_json::Value::Array(values)) => values.len(),
            _ => {
                return Err(Error::Validation(
                    "UNNEST requires an array or SQL NULL".into(),
                ));
            }
        };
        if length > tx.limits().rows || value_bytes(input.value()) > tx.limits().transaction_bytes {
            return Err(Error::ResourceLimit("UNNEST input rows/memory".into()));
        }
        let values = match input.value() {
            Value::Null => Vec::new(),
            Value::Array(values) => values.clone(),
            Value::Json(serde_json::Value::Array(values)) => {
                values.iter().cloned().map(Value::Json).collect()
            }
            _ => {
                return Err(Error::Validation(
                    "UNNEST requires an array or SQL NULL".into(),
                ));
            }
        };
        let mut matched = false;
        for (index, value) in values.into_iter().enumerate() {
            tx.charge(1)?;
            let mut row = left.clone();
            row.provenance = membership;
            row.fields.insert(
                format!("{}.{value_column}", expansion.alias),
                Datum::derived(value, [membership]),
            );
            if let Some(column) = ordinal_column {
                let ordinal = i64::try_from(index)
                    .ok()
                    .and_then(|index| index.checked_add(1))
                    .ok_or_else(|| Error::ResourceLimit("UNNEST ordinal overflow".into()))?;
                row.fields.insert(
                    format!("{}.{column}", expansion.alias),
                    Datum::derived(Value::Int(ordinal), [membership]),
                );
            }
            if let Some(condition) = condition {
                let allowed = tx.evaluate(condition, &row, params)?;
                provenance = provenance.union(allowed.provenance());
                membership = membership.union(allowed.provenance());
                tx.observe_control(allowed.provenance());
                if !allowed.value().as_bool()? {
                    continue;
                }
                row.provenance = row.provenance.union(allowed.provenance());
            }
            matched = true;
            push_row(tx, &mut rows, row, &mut bytes)?;
        }
        if left_join && !matched {
            let mut row = left;
            row.provenance = membership;
            for field in &expansion.scope.fields {
                row.fields
                    .insert(field.clone(), Datum::derived(Value::Null, [membership]));
            }
            push_row(tx, &mut rows, row, &mut bytes)?;
        }
    }
    Ok(Relation { rows, provenance })
}

fn validate_modifiers(query: &ast::Query) -> Result<()> {
    if query.fetch.is_some()
        || !query.locks.is_empty()
        || query.for_clause.is_some()
        || query.settings.is_some()
        || query.format_clause.is_some()
        || !query.pipe_operators.is_empty()
    {
        return Err(unsupported("query modifiers or locking clauses"));
    }
    Ok(())
}

pub(crate) fn validate_query(query: &ast::Query, select: &ast::Select) -> Result<()> {
    validate_modifiers(query)?;
    if !select.optimizer_hints.is_empty()
        || select.select_modifiers.is_some()
        || select.top.is_some()
        || select.exclude.is_some()
        || select.into.is_some()
        || !select.lateral_views.is_empty()
        || select.prewhere.is_some()
        || !select.connect_by.is_empty()
        || !select.cluster_by.is_empty()
        || !select.distribute_by.is_empty()
        || !select.sort_by.is_empty()
        || select.qualify.is_some()
        || select.value_table_mode.is_some()
        || select.flavor != ast::SelectFlavor::Standard
    {
        return Err(unsupported(
            "SELECT modifiers, windows, or nonstandard clauses",
        ));
    }
    if select
        .distinct
        .as_ref()
        .is_some_and(|distinct| !matches!(distinct, ast::Distinct::Distinct))
    {
        return Err(unsupported("DISTINCT ON"));
    }
    Ok(())
}

struct Projection {
    name: String,
    expression: Expr,
}
struct OrderingSpec {
    expression: Expr,
    descending: bool,
    nulls_first: bool,
}

fn select(
    tx: &mut Transaction,
    query: &ast::Query,
    params: &[Datum],
    explain: bool,
) -> Result<LabeledResult> {
    select_with(tx, query, params, explain, &Ctes::default())
}

/// UNION [ALL], INTERSECT and EXCEPT over materialized operands, compared by position.
fn set_body(
    tx: &mut Transaction,
    body: &SetExpr,
    params: &[Datum],
    ctes: &Ctes,
) -> Result<LabeledResult> {
    let (left, op, quantifier, right) = match body {
        SetExpr::Query(query) => return select_with(tx, query, params, false, ctes),
        SetExpr::Select(_) => {
            let query = ast::Query {
                with: None,
                body: Box::new(body.clone()),
                order_by: None,
                limit_clause: None,
                fetch: None,
                locks: Vec::new(),
                for_clause: None,
                settings: None,
                format_clause: None,
                pipe_operators: Vec::new(),
            };
            return select_with(tx, &query, params, false, ctes);
        }
        SetExpr::SetOperation {
            left,
            op,
            set_quantifier,
            right,
        } => (left, op, set_quantifier, right),
        _ => return Err(unsupported("set operation operand")),
    };
    let all = match (op, quantifier) {
        (ast::SetOperator::Union, ast::SetQuantifier::All) => true,
        (
            ast::SetOperator::Union | ast::SetOperator::Intersect | ast::SetOperator::Except,
            ast::SetQuantifier::None | ast::SetQuantifier::Distinct,
        ) => false,
        _ => {
            return Err(unsupported(
                "set operator; UNION [ALL], INTERSECT and EXCEPT are supported",
            ));
        }
    };
    let left = set_body(tx, left, params, ctes)?;
    let mut holding = ctes.clone();
    holding.hold(tx, &left)?;
    let right = set_body(tx, right, params, &holding)?;
    if left.columns.len() != right.columns.len() {
        return Err(Error::Validation("set operation arity".into()));
    }
    let columns = left.columns;
    let mut provenance = left.relation.provenance.union(right.relation.provenance);
    let mut right_rows = Vec::new();
    for row in right.relation.rows {
        provenance = provenance.union(row.provenance());
        let fields = columns
            .iter()
            .zip(&right.columns)
            .map(|(target, source)| {
                let value = row
                    .fields
                    .get(source)
                    .cloned()
                    .ok_or_else(|| Error::Validation("missing projected field".into()))?;
                Ok((target.clone(), value))
            })
            .collect::<Result<_>>()?;
        right_rows.push(LabeledRow {
            fields,
            provenance: row.provenance,
        });
    }
    for row in &left.relation.rows {
        provenance = provenance.union(row.provenance());
    }
    // Membership in the result depends on every operand row.
    tx.observe_control(provenance);
    // ponytail: quadratic comparison, charged per probe like DISTINCT; hash on encoded
    // keys if set operations over large operands matter.
    fn contains(
        tx: &mut Transaction,
        rows: &[LabeledRow],
        row: &LabeledRow,
        columns: &[String],
    ) -> Result<bool> {
        for candidate in rows {
            tx.charge(1)?;
            if row_equal(candidate, row, columns)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    let mut rows: Vec<LabeledRow> = Vec::new();
    match op {
        ast::SetOperator::Union => {
            for row in left.relation.rows.into_iter().chain(right_rows) {
                if all || !contains(tx, &rows, &row, &columns)? {
                    rows.push(row);
                }
            }
        }
        _ => {
            let keep_matching = matches!(op, ast::SetOperator::Intersect);
            for row in left.relation.rows {
                if contains(tx, &right_rows, &row, &columns)? == keep_matching
                    && !contains(tx, &rows, &row, &columns)?
                {
                    rows.push(row);
                }
            }
        }
    }
    if rows.len() > tx.limits().rows {
        return Err(Error::ResourceLimit("SQL result memory/rows".into()));
    }
    for row in &mut rows {
        row.provenance = row.provenance.union(provenance);
        for value in row.fields.values_mut() {
            *value = value.clone().with_provenance(row.provenance);
        }
    }
    Ok(LabeledResult {
        columns,
        relation: Relation { rows, provenance },
        affected: 0,
    })
}

fn select_with(
    tx: &mut Transaction,
    query: &ast::Query,
    params: &[Datum],
    explain: bool,
    outer: &Ctes,
) -> Result<LabeledResult> {
    tx.charge(1)?;
    let mut local;
    let ctes = if let Some(with) = &query.with {
        if explain {
            return Err(unsupported("EXPLAIN of CTEs"));
        }
        local = outer.clone();
        let mut declared = BTreeSet::new();
        for cte in &with.cte_tables {
            if cte.from.is_some() || cte.materialized.is_some() || cte.alias.at.is_some() {
                return Err(unsupported("CTE materialization hints"));
            }
            let name = ident(&cte.alias.name);
            if !declared.insert(name.clone()) {
                return Err(Error::Validation("duplicate CTE name".into()));
            }
            // A CTE sees outer and earlier CTEs, and itself only as a recursive step.
            let result = recursive::cte(tx, cte, &name, params, &local, with.recursive)?;
            local.hold(tx, &result)?;
            local.results.insert(name, Rc::new(result));
        }
        &local
    } else {
        outer
    };
    let select = match query.body.as_ref() {
        SetExpr::Select(select) => select,
        SetExpr::SetOperation { .. } | SetExpr::Query(_) => {
            validate_modifiers(query)?;
            if explain || query.order_by.is_some() || query.limit_clause.is_some() {
                return Err(unsupported(
                    "EXPLAIN, ORDER BY or LIMIT directly on a set operation; wrap it in a derived table",
                ));
            }
            return set_body(tx, query.body.as_ref(), params, ctes);
        }
        _ => return Err(unsupported("query body")),
    };
    validate_query(query, select)?;
    select_body(tx, query, select, params, explain, ctes, None)
}

/// Classifies the subqueries a binder met. One that references a column of `outer` is
/// correlated and left to run per row; the rest are executed once and their values appended
/// to the statement parameters, where they keep row and relation provenance.
fn resolve_subqueries(
    tx: &mut Transaction,
    missing: Vec<ast::Query>,
    params: &[Datum],
    ctes: &mut Ctes,
    subqueries: &mut Subqueries,
    extended: &mut Vec<Datum>,
    outer: Option<&Scope>,
) -> Result<()> {
    for query in missing {
        let text = query.to_string();
        if subqueries.contains_key(&text) {
            continue;
        }
        if let Some(scope) = outer {
            // Bind without executing: reports unknown columns now, whatever the outer
            // row count, and tells whether the outer row is referenced at all.
            let probe = Rc::new(Outer {
                scope: scope.clone(),
                base: params.len(),
                probe: true,
                used: Cell::new(false),
                fields: Default::default(),
                parent: ctes.outer.clone(),
            });
            let mut probing = ctes.clone();
            probing.outer = Some(probe.clone());
            let shape = select_with(tx, &query, params, false, &probing)?;
            if probe.used.get() {
                let columns = shape.columns.len();
                let outer = probe
                    .fields
                    .borrow()
                    .iter()
                    .map(|index| scope.fields[*index].clone())
                    .collect();
                subqueries.insert(text, Resolved::PerRow { columns, outer });
                continue;
            }
        }
        // The subquery sees the caller's parameters and CTEs, never the outer row.
        let result = select_with(tx, &query, params, false, ctes)?;
        ctes.hold(tx, &result)?;
        let found = append_result(tx, &result, extended)?;
        subqueries.insert(text, Resolved::Constant(found));
    }
    Ok(())
}

/// Appends a subquery result to the parameters: its single column's values, then whether
/// it returned a row, then a NULL carrying its provenance.
fn append_result(
    tx: &mut Transaction,
    result: &LabeledResult,
    extended: &mut Vec<Datum>,
) -> Result<Precomputed> {
    let mut provenance = result.relation.provenance;
    for row in &result.relation.rows {
        provenance = provenance.union(row.provenance());
    }
    // Whether and what the subquery returned decides the outer result.
    tx.observe_control(provenance);
    let columns = result.columns.len();
    let start = extended.len();
    if let [column] = result.columns.as_slice() {
        for row in &result.relation.rows {
            let value = row
                .fields
                .get(column)
                .ok_or_else(|| Error::Validation("missing projected field".into()))?;
            extended.push(Datum::derived(
                value.value().clone(),
                [value.provenance(), row.provenance, provenance],
            ));
        }
    }
    let values = start..extended.len();
    extended.push(Datum::derived(
        Value::Bool(!result.relation.rows.is_empty()),
        [provenance],
    ));
    extended.push(Datum::derived(Value::Null, [provenance]));
    Ok(Precomputed {
        columns,
        values,
        exists: extended.len() - 2,
        null: extended.len() - 1,
    })
}

/// Runs each correlated subquery use once per row and stores its value on the row.
// ponytail: one execution per outer row and use, no decorrelation into a join and no
// cache for repeated outer values; the inner query still picks index lookups for
// `inner.column = outer.column`. Rewrite to a semi-join if large outer inputs matter.
fn correlate(
    tx: &mut Transaction,
    rows: &mut [LabeledRow],
    uses: &[&Correlated],
    scope: &Scope,
    params: &[Datum],
    ctes: &Ctes,
) -> Result<()> {
    if uses.is_empty() {
        return Ok(());
    }
    // A field the caller may not read is never handed to the subquery, not even by position.
    let readable: Vec<bool> = scope
        .fields
        .iter()
        .map(|field| scope.resolve(field, Some(tx)).is_ok())
        .collect();
    let mut inner = ctes.clone();
    inner.outer = Some(Rc::new(Outer {
        scope: scope.clone(),
        base: params.len(),
        probe: false,
        used: Cell::new(false),
        fields: Default::default(),
        parent: ctes.outer.clone(),
    }));
    for row in rows {
        let mut extended = params.to_vec();
        for (field, readable) in scope.fields.iter().zip(&readable) {
            extended.push(match row.fields.get(field) {
                Some(value) if *readable => {
                    Datum::derived(value.value().clone(), [value.provenance(), row.provenance])
                }
                _ => Datum::input(Value::Null),
            });
        }
        let base = extended.len();
        for item in uses {
            tx.charge(1)?;
            let result = select_with(tx, &item.query, &extended, false, &inner)?;
            let found = append_result(tx, &result, &mut extended)?;
            let value = tx.evaluate(&subquery_value(&item.kind, &found)?, row, &extended)?;
            extended.truncate(base);
            row.fields.insert(item.column.clone(), value);
        }
    }
    Ok(())
}

fn select_body(
    tx: &mut Transaction,
    query: &ast::Query,
    select: &ast::Select,
    params: &[Datum],
    explain: bool,
    ctes: &Ctes,
    resolved: Option<&Subqueries>,
) -> Result<LabeledResult> {
    let (sources, scope) = sources(tx, &select.from, params, ctes, explain)?;
    let unresolved = Subqueries::new();
    let mut binder = Binder::new(&scope, Some(tx), params);
    if !explain {
        binder.subqueries = Some(resolved.unwrap_or(&unresolved));
    }
    binder.outer = ctes.outer.as_deref();
    binder.named = &select.named_window;
    let predicate = select
        .selection
        .as_ref()
        .map(|expr| binder.bind(expr))
        .transpose()?;
    let (group, grouping_sets) = match &select.group_by {
        GroupByExpr::Expressions(expressions, modifiers) if modifiers.is_empty() => {
            grouping(&mut binder, expressions)?
        }
        _ => {
            return Err(unsupported(
                "GROUP BY ALL or WITH ROLLUP/CUBE/TOTALS modifiers",
            ));
        }
    };
    binder.allow_aggregates = true;
    binder.allow_windows = true;
    let mut projections: Vec<Projection> = Vec::new();
    for item in &select.projection {
        match item {
            SelectItem::UnnamedExpr(expr) => {
                let name = match expr {
                    ast::Expr::Identifier(name) => ident(name),
                    _ => expr.to_string(),
                };
                projections.push(Projection {
                    name,
                    expression: binder.bind(expr)?,
                });
            }
            SelectItem::ExprWithAlias { expr, alias } => {
                projections.push(Projection {
                    name: ident(alias),
                    expression: binder.bind(expr)?,
                });
            }
            SelectItem::Wildcard(options)
                if options == &ast::WildcardAdditionalOptions::default() =>
            {
                for field in scope.fields.iter().filter(|field| !scope.hidden(field)) {
                    let field = scope.resolve(field, Some(tx))?;
                    let name = if sources.len() == 1 {
                        field
                            .split_once('.')
                            .map_or(field.as_str(), |(_, c)| c)
                            .to_string()
                    } else {
                        field.clone()
                    };
                    projections.push(Projection {
                        name,
                        expression: Expr::Column(field),
                    });
                }
            }
            SelectItem::QualifiedWildcard(
                ast::SelectItemQualifiedWildcardKind::ObjectName(prefix),
                options,
            ) if options == &ast::WildcardAdditionalOptions::default() => {
                let prefix = format!("{}.", scope.qualifier(&qualifier_name(prefix)?)?);
                let mut found = false;
                for field in scope
                    .fields
                    .iter()
                    .filter(|field| field.starts_with(&prefix))
                {
                    found = true;
                    let field = scope.resolve(field, Some(tx))?;
                    projections.push(Projection {
                        name: field.clone(),
                        expression: Expr::Column(field),
                    });
                }
                if !found {
                    return Err(Error::Validation("unknown wildcard qualifier".into()));
                }
            }
            _ => return Err(unsupported("projection or wildcard options")),
        }
    }
    if projections.is_empty() {
        return Err(Error::Validation("empty projection".into()));
    }
    let output_names: BTreeSet<_> = projections
        .iter()
        .map(|projection| projection.name.clone())
        .collect();
    if output_names.len() != projections.len() {
        return Err(unsupported("duplicate output names; use unique aliases"));
    }
    // HAVING filters groups before any window is computed.
    binder.allow_windows = false;
    let mut having = select
        .having
        .as_ref()
        .map(|expr| binder.bind(expr))
        .transpose()?;
    binder.allow_windows = true;
    let mut order = Vec::new();
    if let Some(order_by) = &query.order_by {
        if order_by.interpolate.is_some() {
            return Err(unsupported("ORDER BY INTERPOLATE"));
        }
        let OrderByKind::Expressions(expressions) = &order_by.kind else {
            return Err(unsupported("ORDER BY ALL"));
        };
        for item in expressions {
            if item.with_fill.is_some() {
                return Err(unsupported("ORDER BY WITH FILL"));
            }
            let descending = match &item.options.sort {
                None | Some(OrderBySort::Asc) => false,
                Some(OrderBySort::Desc) => true,
                _ => return Err(unsupported("ORDER BY USING")),
            };
            let expression = match &item.expr {
                ast::Expr::Identifier(name)
                    if projections
                        .iter()
                        .any(|projection| projection.name == ident(name)) =>
                {
                    projections
                        .iter()
                        .find(|projection| projection.name == ident(name))
                        .expect("checked alias")
                        .expression
                        .clone()
                }
                ast::Expr::Value(value) if matches!(&value.value, ast::Value::Number(_, _)) => {
                    let ast::Value::Number(number, _) = &value.value else {
                        unreachable!()
                    };
                    let index = number
                        .parse::<usize>()
                        .ok()
                        .and_then(|value| value.checked_sub(1))
                        .and_then(|index| projections.get(index))
                        .ok_or_else(|| {
                            Error::Validation("ORDER BY ordinal out of bounds".into())
                        })?;
                    index.expression.clone()
                }
                _ => binder.bind(&item.expr)?,
            };
            scope.reject_file_ordering(&expression, tx)?;
            order.push(OrderingSpec {
                expression,
                descending,
                nulls_first: item.options.nulls_first.unwrap_or(descending),
            });
        }
    }
    binder.allow_aggregates = false;
    binder.allow_windows = false;
    let (limit, offset) = match &query.limit_clause {
        None => (None, None),
        Some(LimitClause::LimitOffset {
            limit,
            offset,
            limit_by,
        }) if limit_by.is_empty() => (
            limit.as_ref().map(|expr| binder.bind(expr)).transpose()?,
            offset
                .as_ref()
                .map(|offset| binder.bind(&offset.value))
                .transpose()?,
        ),
        _ => return Err(unsupported("LIMIT BY or comma LIMIT")),
    };
    for expression in limit.iter().chain(offset.iter()) {
        let mut referenced = BTreeSet::new();
        columns(expression, &mut referenced);
        if !referenced.is_empty() {
            return Err(Error::Validation(
                "LIMIT/OFFSET cannot reference rows".into(),
            ));
        }
    }
    let aggregates = std::mem::take(&mut binder.aggregates);
    let missing = std::mem::take(&mut binder.missing);
    let single = std::mem::take(&mut binder.single);
    let correlated = std::mem::take(&mut binder.correlated);
    let mut windows = std::mem::take(&mut binder.windows);
    drop(binder);
    if ctes.outer.as_ref().is_some_and(|outer| outer.probing()) {
        // Nested subqueries are bound too: one may read a row further out, which makes
        // this query correlated with it, and its unknown names are reported now.
        for nested in &missing {
            let mut probing = ctes.clone();
            probing.outer = Some(Rc::new(Outer {
                scope: scope.clone(),
                base: params.len(),
                probe: true,
                used: Cell::new(false),
                fields: Default::default(),
                parent: ctes.outer.clone(),
            }));
            let shape = select_with(tx, nested, params, false, &probing)?;
            if shape.columns.len() != 1 && single.contains(&nested.to_string()) {
                return Err(Error::Validation(
                    "IN, LIKE ANY or scalar subquery must return one column".into(),
                ));
            }
        }
        return Ok(LabeledResult {
            columns: projections.into_iter().map(|p| p.name).collect(),
            relation: Relation {
                rows: vec![],
                provenance: Provenance::Durable,
            },
            affected: 0,
        });
    }
    if !missing.is_empty() {
        if resolved.is_some() {
            return Err(Error::Validation("unresolved subquery expression".into()));
        }
        // ponytail: binding restarts with the subquery values as parameters, so derived
        // tables in FROM are materialized a second time; bind once if that shows up.
        let mut held = ctes.clone();
        let mut extended = params.to_vec();
        let mut subqueries = Subqueries::new();
        resolve_subqueries(
            tx,
            missing,
            params,
            &mut held,
            &mut subqueries,
            &mut extended,
            Some(&scope),
        )?;
        return select_body(
            tx,
            query,
            select,
            &extended,
            false,
            &held,
            Some(&subqueries),
        );
    }
    let grouped = !aggregates.is_empty() || !group.is_empty() || grouping_sets.is_some();
    // Uses the WHERE clause needs are computed before filtering, the rest only for the
    // rows that pass it. A use inside an IN operand pulls the uses that operand needs.
    let mut early = BTreeSet::new();
    if let Some(predicate) = &predicate {
        columns(predicate, &mut early);
    }
    for item in correlated.iter().rev() {
        if early.contains(&item.column)
            && let SubqueryKind::In { value, .. } = &item.kind
        {
            columns(value, &mut early);
        }
    }
    let (before, after): (Vec<_>, Vec<_>) = correlated
        .iter()
        .partition(|item| early.contains(&item.column));
    // Outside WHERE, a correlated subquery of a grouped query runs once per group, so
    // the only outer values it may read are the ones every row of a group shares.
    if grouped && !after.is_empty() {
        for item in &after {
            for field in &item.outer {
                if !group.contains(&Expr::Column(field.clone())) {
                    return Err(Error::Validation(
                        "a correlated subquery in a grouped query may reference only GROUP BY columns outside WHERE".into(),
                    ));
                }
            }
            // The operand of `x IN (subquery)` is evaluated per group as well.
            if let SubqueryKind::In { value, .. } = &item.kind {
                let mut referenced = BTreeSet::new();
                columns(value, &mut referenced);
                for name in referenced {
                    if !aggregates.iter().any(|aggregate| aggregate.name == name)
                        && !group.contains(&Expr::Column(name))
                    {
                        return Err(Error::Validation(
                            "nonaggregate column must occur in GROUP BY".into(),
                        ));
                    }
                }
            }
        }
    }
    if grouped {
        for expression in projections
            .iter_mut()
            .map(|projection| &mut projection.expression)
            .chain(having.iter_mut())
            .chain(order.iter_mut().map(|order| &mut order.expression))
            .chain(windows.iter_mut().flat_map(window::expressions_mut))
        {
            replace_grouping(expression, &group, grouping_sets.is_some())?;
            replace_group_keys(expression, &group);
        }
        // Windows of a grouped query run over its groups, so they obey the same rule.
        let mut allowed = (0..group.len())
            .map(|index| format!("__group_{index}"))
            .collect::<BTreeSet<_>>();
        allowed.extend(aggregates.iter().map(|aggregate| aggregate.name.clone()));
        allowed.extend(windows.iter().map(|window| window.column.clone()));
        allowed.extend(after.iter().map(|item| item.column.clone()));
        allowed.extend((0..group.len()).map(|index| format!("__grouping_{index}")));
        for expression in projections
            .iter_mut()
            .map(|p| &mut p.expression)
            .chain(having.iter_mut())
            .chain(order.iter_mut().map(|o| &mut o.expression))
            .chain(windows.iter_mut().flat_map(window::expressions_mut))
        {
            let mut referenced = BTreeSet::new();
            columns(expression, &mut referenced);
            if !referenced.is_subset(&allowed) {
                return Err(Error::Validation(
                    "nonaggregate column must occur in GROUP BY".into(),
                ));
            }
        }
    } else if having.is_some() {
        return Err(unsupported("HAVING requires GROUP BY or an aggregate"));
    }
    let mut covered = false;
    let point = if sources.len() == 1 {
        access_path(&sources[0], predicate.as_ref(), params, &[], &mut covered)
    } else if joins_cannot_fail(&sources) {
        access_path(
            &sources[0],
            predicate.as_ref(),
            params,
            &sources[1..],
            &mut false,
        )
    } else {
        None
    };
    let pushed = pushed_filters(&sources, predicate.as_ref(), params);
    if explain {
        for source in &sources {
            if let SourceKind::Table(table) = &source.kind {
                for column in &table.columns {
                    tx.check_field(&table.name, &column.name)?;
                }
            }
        }
        let mut operators: Vec<String> = sources
            .iter()
            .enumerate()
            .map(|(position, source)| match &source.kind {
                SourceKind::Table(table) => match point.as_ref().filter(|_| position == 0) {
                    Some(Access::Index { name, .. }) => format!(
                        "Ordered-index lookup {name} on {} (exact key; predicate rechecked; transaction snapshot)",
                        table.name
                    ),
                    Some(Access::Range { name, .. }) => format!(
                        "Ordered-index range {name} on {} (key prefix and bounds; predicate rechecked; transaction snapshot)",
                        table.name
                    ),
                    Some(Access::PrimaryAny(keys)) => format!(
                        "Primary-key lookups {} ({} keys; predicate rechecked; transaction snapshot)",
                        table.name,
                        keys.len()
                    ),
                    Some(Access::IndexAny { name, keys }) => format!(
                        "Ordered-index lookups {name} on {} ({} keys; predicate rechecked; transaction snapshot)",
                        table.name,
                        keys.len()
                    ),
                    Some(Access::Primary(_)) => format!(
                        "Primary-key lookup {} (canonical primary path; transaction snapshot)",
                        table.name
                    ),
                    Some(Access::PrimaryRange { .. }) => format!("Primary-key range {} (bounds; predicate rechecked; transaction snapshot)", table.name),
                    None => format!(
                        "Scan {} (canonical primary path; transaction snapshot)",
                        table.name
                    ),
                },
                SourceKind::Unnest { .. } => format!(
                    "Bounded correlated array expansion {} (1-based ordinality; no spill)",
                    source.alias
                ),
                SourceKind::Derived(_) => format!("Materialized relation {}", source.alias),
                SourceKind::Lateral { .. } => format!(
                    "Lateral relation {} (one execution per row to its left)",
                    source.alias
                ),
            })
            .collect();
        if sources.len() > 1 {
            let mut left_fields = Vec::new();
            for source in &sources {
                if let Some((_, column, index)) = join::probe_path(source, &left_fields) {
                    operators.push(format!(
                        "Index-probe join {} on {column} via {} (at most {} distinct outer keys of the column's exact type; otherwise scan)",
                        source.alias,
                        index.unwrap_or("primary key"),
                        join::INDEX_JOIN_KEYS
                    ));
                }
                left_fields.extend(source.scope.fields.iter().cloned());
            }
            for (source, filter) in sources.iter().zip(&pushed) {
                if filter.is_some() {
                    operators.push(format!(
                        "Filter {} before its join (its own comparisons with constants; rechecked after)",
                        source.alias
                    ));
                }
            }
            operators.push("Bounded join: scalar equality hash lookup with nested-loop fallback; outer NULL padding".into());
        }
        if predicate.is_some() {
            operators.push("Policy-aware filter".into());
        }
        if grouped {
            operators.push("Bounded aggregate".into());
        }
        if !windows.is_empty() {
            operators.push("Window: partition, sort and default frame in memory".into());
        }
        operators.push("Authorized projection".into());
        if !order.is_empty() {
            operators.push("In-memory stable sort; no volatile spill".into());
        }
        if limit.is_some() {
            operators.push("Limit after filters and authorization".into());
        }
        return Ok(LabeledResult {
            columns: vec!["plan".into()],
            relation: singleton(
                [(
                    "plan".into(),
                    Datum::input(Value::Text(operators.join("; "))),
                )],
                Provenance::Durable,
            ),
            affected: 0,
        });
    }
    // The streamed aggregate groups by every key at once, not per grouping set.
    let streamed = if before.is_empty() && after.is_empty() && grouped && grouping_sets.is_none() {
        streaming::aggregate(
            tx,
            &sources,
            predicate.as_ref(),
            &group,
            &aggregates,
            params,
            point.as_ref(),
        )?
    } else if before.is_empty()
        && after.is_empty()
        // Window functions need every filtered row before ordering and LIMIT.
        && windows.is_empty()
        // The streamed join does not add the merged columns of USING.
        && sources.iter().all(|source| source.merged.is_empty())
        && !grouped
        && predicate.is_none()
        && select.distinct.is_none()
    {
        match streaming::ordered_join(
            tx,
            &sources,
            &projections,
            &order,
            limit.as_ref(),
            offset.as_ref(),
            params,
        )? {
            Some(relation) => Some(relation),
            None => streaming::top_rows(
                tx,
                &sources,
                &projections,
                &order,
                limit.as_ref(),
                offset.as_ref(),
                params,
            )?,
        }
    } else {
        None
    };
    let already_aggregated = grouped && streamed.is_some();
    // Window partition, ordering and argument columns are not in this column list.
    let fields =
        if sources.len() == 1 && before.is_empty() && after.is_empty() && windows.is_empty() {
            let mut referenced = BTreeSet::new();
            for expression in projections
                .iter()
                .map(|p| &p.expression)
                .chain(predicate.iter())
                .chain(order.iter().map(|o| &o.expression))
                .chain(group.iter())
                .chain(aggregates.iter().filter_map(|a| a.argument.as_ref()))
            {
                columns(expression, &mut referenced);
            }
            let prefix = format!("{}.", sources[0].alias);
            Some(
                referenced
                    .into_iter()
                    .filter_map(|name| name.strip_prefix(&prefix).map(str::to_owned))
                    .collect(),
            )
        } else {
            None
        };
    // Rows of one table read by primary key, a primary-key range or a scan arrive in
    // primary-key order, so an ascending ORDER BY on that key has nothing to do.
    let arrives_ordered = streamed.is_none()
        && !grouped
        && windows.is_empty()
        && matches!(
            point,
            None | Some(Access::Primary(_) | Access::PrimaryAny(_) | Access::PrimaryRange { .. })
        )
        && matches!(sources.as_slice(), [source] if ordered_by_primary_key(source, &order));
    // Only rows read here by the chosen lookup, with no subquery value in the predicate.
    let rows_are_lookup_rows = streamed.is_none() && before.is_empty();
    let mut relation = match streamed {
        Some(relation) => relation,
        None => load_sources(
            tx,
            &sources,
            params,
            point.as_ref(),
            fields.as_ref(),
            &pushed,
        )?,
    };
    correlate(tx, &mut relation.rows, &before, &scope, params, ctes)?;
    if covered && rows_are_lookup_rows && predicate.is_some() && !already_aggregated {
        // The lookup key is the predicate: the rows are exactly those it accepts, and its
        // operands carry no label the relation does not already have.
        tx.observe_control(relation.provenance);
    } else if let Some(predicate) = predicate.filter(|_| !already_aggregated) {
        tx.observe_control(relation.provenance);
        let mut retained = Vec::new();
        for mut row in relation.rows {
            tx.charge(1)?;
            let result = tx.evaluate(&predicate, &row, params)?;
            relation.provenance = relation.provenance.union(result.provenance());
            tx.observe_control(result.provenance());
            if result.value().as_bool()? {
                row.provenance = row.provenance.union(result.provenance());
                retained.push(row);
            }
        }
        relation.rows = retained;
    }
    if !grouped {
        correlate(tx, &mut relation.rows, &after, &scope, params, ctes)?;
    }
    if let Some(sets) = &grouping_sets {
        // One aggregation per grouping set over the same filtered rows; keys a set
        // leaves out are NULL in its rows.
        // ponytail: the input is copied and regrouped per set. Aggregate the finest set
        // once and roll it up if grouping sets over large inputs matter.
        let mut rows = Vec::new();
        for set in sets {
            tx.charge(relation.rows.len() as u64 + 1)?;
            let keys: Vec<Expr> = set.iter().map(|index| group[*index].clone()).collect();
            let part = aggregate(tx, relation.clone(), &keys, &aggregates, params)?;
            relation.provenance = relation.provenance.union(part.provenance);
            for mut row in part.rows {
                let values: Vec<Datum> = (0..set.len())
                    .map(|position| {
                        row.fields
                            .remove(&format!("__group_{position}"))
                            .ok_or(Error::Corruption)
                    })
                    .collect::<Result<_>>()?;
                for (index, key) in group.iter().enumerate() {
                    row.fields.insert(
                        format!("__group_{index}"),
                        Datum::derived(Value::Null, [part.provenance]),
                    );
                    // A correlated subquery reads a key this set leaves out as NULL too.
                    if !set.contains(&index)
                        && let Expr::Column(name) = key
                    {
                        row.fields
                            .insert(name.clone(), Datum::derived(Value::Null, [part.provenance]));
                    }
                    // GROUPING(key): 1 where this set leaves the key out.
                    row.fields.insert(
                        format!("__grouping_{index}"),
                        Datum::derived(
                            Value::Int(i64::from(!set.contains(&index))),
                            [part.provenance],
                        ),
                    );
                }
                for (index, value) in set.iter().zip(values) {
                    row.fields.insert(format!("__group_{index}"), value);
                }
                rows.push(row);
                if rows.len() > tx.limits().rows {
                    return Err(Error::ResourceLimit("SQL result memory/rows".into()));
                }
            }
        }
        relation.rows = rows;
        correlate(tx, &mut relation.rows, &after, &scope, params, ctes)?;
    } else if grouped && !already_aggregated {
        relation = aggregate(tx, relation, &group, &aggregates, params)?;
        // Each group row still carries the fields of its first row; the checks above
        // let a subquery read only those every row of the group shares. The streamed
        // aggregate is taken only when there is no correlated use.
        correlate(tx, &mut relation.rows, &after, &scope, params, ctes)?;
    }
    if let Some(having) = having {
        tx.observe_control(relation.provenance);
        let mut retained = Vec::new();
        for mut row in relation.rows {
            tx.charge(1)?;
            let result = tx.evaluate(&having, &row, params)?;
            relation.provenance = relation.provenance.union(result.provenance());
            tx.observe_control(result.provenance());
            if result.value().as_bool()? {
                row.provenance = row.provenance.union(result.provenance());
                retained.push(row);
            }
        }
        relation.rows = retained;
    }
    window::compute(tx, &mut relation, &windows, params)?;
    let mut evaluated = Vec::new();
    let mut output_bytes = 0usize;
    for source in relation.rows {
        tx.charge(1)?;
        let mut output = LabeledRow {
            fields: BTreeMap::new(),
            provenance: source.provenance.union(relation.provenance),
        };
        for projection in &projections {
            let value = tx.evaluate(&projection.expression, &source, params)?;
            output.fields.insert(projection.name.clone(), value);
        }
        let mut keys = Vec::new();
        for ordering in &order {
            let value = tx.evaluate(&ordering.expression, &source, params)?;
            if matches!(value.value(), Value::File(_)) {
                return Err(unsupported("ordering object-storage files"));
            }
            relation.provenance = relation.provenance.union(value.provenance());
            keys.push(value);
        }
        output_bytes = output_bytes
            .saturating_add(row_bytes(&output))
            .saturating_add(
                keys.iter()
                    .map(|key| value_bytes(key.value()))
                    .sum::<usize>(),
            );
        if output_bytes > tx.limits().transaction_bytes || evaluated.len() >= tx.limits().rows {
            return Err(Error::ResourceLimit("SQL result memory/rows".into()));
        }
        evaluated.push((output, keys));
    }
    if !order.is_empty() {
        tx.observe_control(relation.provenance);
        let scratch_bytes = evaluated
            .len()
            .saturating_mul(2 * std::mem::size_of::<usize>());
        if output_bytes.saturating_add(scratch_bytes) > tx.limits().transaction_bytes {
            return Err(Error::ResourceLimit("SQL sort memory".into()));
        }
        // With a LIMIT only the first rows are wanted: select them, then order just those.
        let wanted = if select.distinct.is_none()
            && limit
                .iter()
                .chain(offset.iter())
                .all(|expr| matches!(expr, Expr::Literal(_) | Expr::Param(_)))
        {
            let empty = LabeledRow::default();
            let limit = bound_count(tx, limit.as_ref(), &empty, params, usize::MAX)?.0;
            let offset = bound_count(tx, offset.as_ref(), &empty, params, 0)?.0;
            limit.checked_add(offset)
        } else {
            None
        };
        match wanted {
            _ if arrives_ordered => {}
            Some(wanted) if wanted < evaluated.len() && keys_always_compare(&evaluated) => {
                keep_first(tx, &mut evaluated, &order, wanted)?
            }
            _ => sort_results(tx, &mut evaluated, &order)?,
        }
    }
    let names: Vec<_> = projections
        .iter()
        .map(|projection| projection.name.clone())
        .collect();
    let mut rows: Vec<LabeledRow> = Vec::new();
    for (mut row, _) in evaluated {
        row.provenance = row.provenance.union(relation.provenance);
        if select.distinct.is_some() {
            let mut duplicate = false;
            for previous in &rows {
                tx.charge(1)?;
                if row_equal(previous, &row, &names)? {
                    duplicate = true;
                    break;
                }
            }
            if duplicate {
                continue;
            }
        }
        rows.push(row);
    }
    let empty = LabeledRow::default();
    let offset = bound_count(tx, offset.as_ref(), &empty, params, 0)?;
    let limit = bound_count(tx, limit.as_ref(), &empty, params, usize::MAX)?;
    relation.provenance = relation.provenance.union(offset.1).union(limit.1);
    if query.limit_clause.is_some() {
        tx.observe_control(relation.provenance);
    }
    let rows = rows
        .into_iter()
        .skip(offset.0)
        .take(limit.0)
        .map(|mut row| {
            row.provenance = row.provenance.union(relation.provenance);
            for value in row.fields.values_mut() {
                *value = value.clone().with_provenance(row.provenance);
            }
            row
        })
        .collect();
    Ok(LabeledResult {
        columns: names,
        relation: Relation {
            rows,
            provenance: relation.provenance,
        },
        affected: 0,
    })
}

/// Grouping sets as indexes into the GROUP BY keys.
type GroupingSets = Vec<Vec<usize>>;

/// Binds GROUP BY into its distinct key expressions and, when it uses ROLLUP, CUBE or
/// GROUPING SETS, the grouping sets as indexes into those keys. Several elements combine
/// as the cross product of their sets, as SQL defines.
fn grouping(
    binder: &mut Binder,
    expressions: &[ast::Expr],
) -> Result<(Vec<Expr>, Option<GroupingSets>)> {
    const KEYS: usize = 16;
    const SETS: usize = 64;
    let mut group: Vec<Expr> = Vec::new();
    let key = |binder: &mut Binder, group: &mut Vec<Expr>, expr: &ast::Expr| -> Result<usize> {
        let bound = binder.bind(expr)?;
        if let Some(index) = group.iter().position(|existing| *existing == bound) {
            return Ok(index);
        }
        group.push(bound);
        Ok(group.len() - 1)
    };
    let mut sets: Vec<Vec<usize>> = vec![vec![]];
    let mut special = false;
    for expression in expressions {
        // Each list entry of ROLLUP, CUBE or GROUPING SETS is a group of key columns.
        let columns = |binder: &mut Binder, group: &mut Vec<Expr>, lists: &[Vec<ast::Expr>]| {
            lists
                .iter()
                .map(|list| {
                    list.iter()
                        .map(|expr| key(binder, group, expr))
                        .collect::<Result<Vec<usize>>>()
                })
                .collect::<Result<Vec<Vec<usize>>>>()
        };
        let choices: Vec<Vec<usize>> = match expression {
            ast::Expr::Rollup(lists) => {
                special = true;
                let lists = columns(binder, &mut group, lists)?;
                (0..=lists.len())
                    .rev()
                    .map(|length| lists[..length].concat())
                    .collect()
            }
            ast::Expr::Cube(lists) => {
                special = true;
                let lists = columns(binder, &mut group, lists)?;
                if lists.len() > 6 {
                    return Err(Error::ResourceLimit("CUBE columns".into()));
                }
                (0..1usize << lists.len())
                    .rev()
                    .map(|mask| {
                        lists
                            .iter()
                            .enumerate()
                            .filter(|(bit, _)| mask & (1 << (lists.len() - 1 - bit)) != 0)
                            .flat_map(|(_, list)| list.iter().copied())
                            .collect()
                    })
                    .collect()
            }
            ast::Expr::GroupingSets(lists) => {
                special = true;
                columns(binder, &mut group, lists)?
            }
            plain => vec![vec![key(binder, &mut group, plain)?]],
        };
        if choices.is_empty() || sets.len().saturating_mul(choices.len()) > SETS {
            return Err(Error::ResourceLimit("grouping sets".into()));
        }
        sets = sets
            .iter()
            .flat_map(|set| {
                choices.iter().map(move |choice| {
                    let mut combined = set.clone();
                    for index in choice {
                        if !combined.contains(index) {
                            combined.push(*index);
                        }
                    }
                    combined
                })
            })
            .collect();
    }
    if group.len() > KEYS {
        return Err(Error::ResourceLimit("GROUP BY keys".into()));
    }
    Ok((group, special.then_some(sets)))
}

/// Rewrites `GROUPING(key)` to the per-row marker the grouping sets write, or to 0 in a
/// query without grouping sets, where no key is ever left out.
fn replace_grouping(expression: &mut Expr, group: &[Expr], sets: bool) -> Result<()> {
    match expression {
        Expr::Call { name, args } if name.eq_ignore_ascii_case("GROUPING") => {
            let [argument] = args.as_slice() else {
                return Err(unsupported("GROUPING with other than one argument"));
            };
            let index = group
                .iter()
                .position(|key| key == argument)
                .ok_or_else(|| {
                    Error::Validation("GROUPING argument must be a GROUP BY key".into())
                })?;
            *expression = if sets {
                Expr::Column(format!("__grouping_{index}"))
            } else {
                Expr::Literal(Value::Int(0))
            };
        }
        Expr::Binary { left, right, .. } => {
            replace_grouping(left, group, sets)?;
            replace_grouping(right, group, sets)?;
        }
        Expr::Not(expression) | Expr::IsNull(expression) => {
            replace_grouping(expression, group, sets)?;
        }
        Expr::Call { args, .. } => {
            for expression in args {
                replace_grouping(expression, group, sets)?;
            }
        }
        Expr::Literal(_) | Expr::Column(_) | Expr::Param(_) => {}
    }
    Ok(())
}

fn replace_group_keys(expression: &mut Expr, group: &[Expr]) {
    if let Some(index) = group.iter().position(|key| key == expression) {
        *expression = Expr::Column(format!("__group_{index}"));
        return;
    }
    match expression {
        Expr::Binary { left, right, .. } => {
            replace_group_keys(left, group);
            replace_group_keys(right, group);
        }
        Expr::Not(expression) | Expr::IsNull(expression) => replace_group_keys(expression, group),
        Expr::Call { args, .. } => {
            for expression in args {
                replace_group_keys(expression, group);
            }
        }
        Expr::Literal(_) | Expr::Column(_) | Expr::Param(_) => {}
    }
}

fn bound_count(
    tx: &mut Transaction,
    expression: Option<&Expr>,
    row: &LabeledRow,
    params: &[Datum],
    default: usize,
) -> Result<(usize, Provenance)> {
    let Some(expression) = expression else {
        return Ok((default, Provenance::Durable));
    };
    let value = tx.evaluate(expression, row, params)?;
    let Value::Int(count) = value.value() else {
        return Err(Error::Validation("LIMIT/OFFSET requires integer".into()));
    };
    Ok((
        usize::try_from(*count).map_err(|_| Error::Validation("negative LIMIT/OFFSET".into()))?,
        value.provenance(),
    ))
}

fn compare_order(left: &Value, right: &Value, spec: &OrderingSpec) -> Result<Ordering> {
    Ok(match (left == &Value::Null, right == &Value::Null) {
        (true, true) => Ordering::Equal,
        (true, false) => {
            if spec.nulls_first {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (false, true) => {
            if spec.nulls_first {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        (false, false) => {
            let compared = left.compare(right)?;
            if spec.descending {
                compared.reverse()
            } else {
                compared
            }
        }
    })
}

/// Whether `order` is exactly the table's primary key, ascending, over key types whose
/// stored order is their SQL order.
fn ordered_by_primary_key(source: &Source, order: &[OrderingSpec]) -> bool {
    let SourceKind::Table(table) = &source.kind else {
        return false;
    };
    !order.is_empty()
        && order.len() == table.primary_key.len()
        && order.iter().zip(&table.primary_key).all(|(spec, key)| {
            !spec.descending
                && matches!(&spec.expression, Expr::Column(name)
                    if name.strip_prefix(&source.alias).and_then(|rest| rest.strip_prefix('.'))
                        == Some(key.as_str()))
                && table.columns.iter().any(|column| {
                    &column.name == key
                        && matches!(
                            column.data_type,
                            DataType::Int | DataType::Text | DataType::Timestamp
                        )
                })
        })
}

/// Whether no comparison between two rows' ordering keys can fail: every key column holds
/// one plain scalar type, apart from NULLs. A partial selection compares fewer pairs than
/// the full sort, so it is used only when no pair could have raised an error.
fn keys_always_compare(rows: &[(LabeledRow, Vec<Datum>)]) -> bool {
    let Some((_, first)) = rows.first() else {
        return true;
    };
    (0..first.len()).all(|column| {
        let mut kind = None;
        rows.iter().all(|(_, keys)| match keys[column].value() {
            Value::Null => true,
            value @ (Value::Int(_) | Value::Text(_) | Value::Bool(_)) => {
                let this = std::mem::discriminant(value);
                *kind.get_or_insert(this) == this
            }
            _ => false,
        })
    })
}

/// Leaves the first `wanted` rows of the stable ordering, in order, and drops the rest.
fn keep_first(
    tx: &mut Transaction,
    rows: &mut Vec<(LabeledRow, Vec<Datum>)>,
    order: &[OrderingSpec],
    wanted: usize,
) -> Result<()> {
    // One unit per row for the selection and per kept row for its ordering.
    tx.charge(rows.len() as u64 + wanted as u64)?;
    if wanted == 0 {
        rows.clear();
        return Ok(());
    }
    // Ties keep their input order, as the full stable sort does.
    let compare = |a: &usize, b: &usize| {
        for ((x, y), spec) in rows[*a].1.iter().zip(&rows[*b].1).zip(order) {
            match compare_order(x.value(), y.value(), spec) {
                Ok(Ordering::Equal) | Err(_) => {}
                Ok(decided) => return decided,
            }
        }
        a.cmp(b)
    };
    let mut indices: Vec<usize> = (0..rows.len()).collect();
    indices.select_nth_unstable_by(wanted - 1, compare);
    indices.truncate(wanted);
    indices.sort_unstable_by(compare);
    let mut slots: Vec<_> = std::mem::take(rows).into_iter().map(Some).collect();
    *rows = indices
        .into_iter()
        .map(|index| slots[index].take().ok_or(Error::Corruption))
        .collect::<Result<_>>()?;
    Ok(())
}

fn sort_results(
    tx: &mut Transaction,
    rows: &mut [(LabeledRow, Vec<Datum>)],
    order: &[OrderingSpec],
) -> Result<()> {
    let count = rows.len();
    let mut indices = (0..count).collect::<Vec<_>>();
    let mut scratch = vec![0usize; count];
    let mut width = 1usize;
    while width < count {
        let block = width.saturating_mul(2);
        for start in (0..count).step_by(block) {
            let middle = start.saturating_add(width).min(count);
            let end = start.saturating_add(block).min(count);
            let (mut left, mut right) = (start, middle);
            for destination in &mut scratch[start..end] {
                tx.charge(1)?;
                let take_left = if right == end {
                    true
                } else if left == middle {
                    false
                } else {
                    let a = &rows[indices[left]].1;
                    let b = &rows[indices[right]].1;
                    let mut comparison = Ordering::Equal;
                    for ((a, b), spec) in a.iter().zip(b).zip(order) {
                        comparison = compare_order(a.value(), b.value(), spec)?;
                        if comparison != Ordering::Equal {
                            break;
                        }
                    }
                    comparison != Ordering::Greater
                };
                if take_left {
                    *destination = indices[left];
                    left += 1;
                } else {
                    *destination = indices[right];
                    right += 1;
                }
            }
        }
        std::mem::swap(&mut indices, &mut scratch);
        width = block;
    }
    // Sort indices fallibly before moving rows; a failed comparison cannot panic or clone payloads.
    for (destination, original) in indices.into_iter().enumerate() {
        scratch[original] = destination;
    }
    for position in 0..count {
        while scratch[position] != position {
            tx.charge(1)?;
            let destination = scratch[position];
            rows.swap(position, destination);
            scratch.swap(position, destination);
        }
    }
    Ok(())
}

pub(crate) fn value_bytes(value: &Value) -> usize {
    match value {
        Value::Text(text) => text.len().saturating_add(32),
        Value::Bytes(bytes) => bytes.len().saturating_add(32),
        Value::Array(values) => values.iter().fold(32usize, |size, value| {
            size.saturating_add(value_bytes(value))
        }),
        Value::Json(value) => json_bytes(value),
        _ => 32,
    }
}

fn json_bytes(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::String(text) => text.len().saturating_add(32),
        serde_json::Value::Array(values) => values.iter().fold(32usize, |size, value| {
            size.saturating_add(json_bytes(value))
        }),
        serde_json::Value::Object(values) => values.iter().fold(32usize, |size, (name, value)| {
            size.saturating_add(name.len())
                .saturating_add(json_bytes(value))
                .saturating_add(64)
        }),
        _ => 32,
    }
}

fn row_bytes(row: &LabeledRow) -> usize {
    row.fields.iter().fold(32usize, |bytes, (name, value)| {
        bytes
            .saturating_add(name.len())
            .saturating_add(value_bytes(value.value()))
            .saturating_add(64)
    })
}

fn push_row(
    tx: &mut Transaction,
    rows: &mut Vec<LabeledRow>,
    row: LabeledRow,
    bytes: &mut usize,
) -> Result<()> {
    *bytes = bytes.saturating_add(row_bytes(&row));
    if *bytes > tx.limits().transaction_bytes || rows.len() >= tx.limits().rows {
        return Err(Error::ResourceLimit("SQL intermediate memory/rows".into()));
    }
    rows.push(row);
    Ok(())
}

fn row_equal(a: &LabeledRow, b: &LabeledRow, columns: &[String]) -> Result<bool> {
    for column in columns {
        let a = a
            .fields
            .get(column)
            .ok_or_else(|| Error::Validation("missing projected field".into()))?
            .value();
        let b = b
            .fields
            .get(column)
            .ok_or_else(|| Error::Validation("missing projected field".into()))?
            .value();
        if a.compare(b)? != Ordering::Equal {
            return Ok(false);
        }
    }
    Ok(true)
}

fn aggregate(
    tx: &mut Transaction,
    source: Relation,
    group: &[Expr],
    aggregates: &[Aggregate],
    params: &[Datum],
) -> Result<Relation> {
    let mut provenance = source.provenance;
    let mut groups: Vec<(Vec<Datum>, Vec<LabeledRow>)> = Vec::new();
    tx.observe_control(source.provenance);
    for row in source.rows {
        tx.charge(1)?;
        let mut keys = Vec::new();
        for expression in group {
            let value = tx.evaluate(expression, &row, params)?;
            provenance = provenance.union(value.provenance());
            tx.observe_control(value.provenance());
            keys.push(value);
        }
        let mut position = None;
        for (index, (previous, _)) in groups.iter().enumerate() {
            tx.charge(1)?;
            let mut equal = previous.len() == keys.len();
            for (a, b) in previous.iter().zip(&keys) {
                if a.value().compare(b.value())? != Ordering::Equal {
                    equal = false;
                    break;
                }
            }
            if equal {
                position = Some(index);
                break;
            }
        }
        if let Some(index) = position {
            groups[index].1.push(row);
        } else {
            groups.push((keys, vec![row]));
        }
    }
    if groups.is_empty() && group.is_empty() {
        groups.push((Vec::new(), Vec::new()));
    }
    let mut result = Vec::new();
    for (keys, rows) in groups {
        tx.charge(1)?;
        let mut output = rows.first().cloned().unwrap_or_default();
        output.provenance = output.provenance.union(provenance);
        for (index, value) in keys.into_iter().enumerate() {
            output.fields.insert(
                format!("__group_{index}"),
                value.with_provenance(provenance),
            );
        }
        for aggregate in aggregates {
            let value = aggregate_value(tx, &rows, aggregate, params, provenance)?;
            output.fields.insert(aggregate.name.clone(), value);
        }
        result.push(output);
    }
    Ok(Relation {
        rows: result,
        provenance,
    })
}

fn aggregate_value(
    tx: &mut Transaction,
    rows: &[LabeledRow],
    aggregate: &Aggregate,
    params: &[Datum],
    provenance: Provenance,
) -> Result<Datum> {
    let mut dependencies = provenance;
    let mut values: Vec<Datum> = Vec::new();
    for row in rows {
        tx.charge(1)?;
        dependencies = dependencies.union(row.provenance);
        let value = if let Some(expr) = &aggregate.argument {
            tx.evaluate(expr, row, params)?
        } else {
            Datum::input(Value::Int(1))
        };
        dependencies = dependencies.union(value.provenance());
        if value.value() == &Value::Null {
            continue;
        }
        if aggregate.distinct {
            let mut duplicate = false;
            for previous in &values {
                tx.charge(1)?;
                if previous.value().compare(value.value())? == Ordering::Equal {
                    duplicate = true;
                    break;
                }
            }
            if duplicate {
                continue;
            }
        }
        values.push(value);
    }
    if aggregate.kind == "COUNT" {
        return Ok(Datum::derived(
            Value::Int(
                i64::try_from(values.len())
                    .map_err(|_| Error::ResourceLimit("aggregate count".into()))?,
            ),
            [dependencies],
        ));
    }
    let Some(first) = values.first() else {
        return Ok(Datum::derived(Value::Null, [dependencies]));
    };
    let mut total = first.clone();
    match aggregate.kind.as_str() {
        "MIN" | "MAX" => {
            for value in &values[1..] {
                tx.charge(1)?;
                let compared = value.value().compare(total.value())?;
                if (aggregate.kind == "MIN" && compared == Ordering::Less)
                    || (aggregate.kind == "MAX" && compared == Ordering::Greater)
                {
                    total = value.clone();
                }
            }
        }
        "SUM" | "AVG" => {
            if !matches!(
                total.value(),
                Value::Int(_) | Value::Decimal { .. } | Value::Float(_)
            ) {
                return Err(Error::Validation("SUM/AVG requires numeric input".into()));
            }
            for value in &values[1..] {
                tx.charge(1)?;
                let context = LabeledRow {
                    fields: [("a".into(), total), ("b".into(), value.clone())]
                        .into_iter()
                        .collect(),
                    provenance: dependencies,
                };
                total = tx.evaluate(
                    &Expr::Binary {
                        left: Box::new(Expr::Column("a".into())),
                        op: BinaryOp::Add,
                        right: Box::new(Expr::Column("b".into())),
                    },
                    &context,
                    &[],
                )?;
            }
            if aggregate.kind == "AVG" {
                let value = streaming::average(total.value(), values.len())?;
                total = Datum::derived(value, [dependencies]);
            }
        }
        _ => return Err(unsupported("aggregate")),
    }
    Ok(total.with_provenance(dependencies))
}

/// RETURNING reads each written row back through the ordinary authorized read, so row
/// policies and field denial apply exactly as they do to SELECT. Columns only.
struct Returning {
    table: String,
    columns: Option<Vec<String>>,
    rows: Vec<LabeledRow>,
    provenance: Provenance,
}

impl Returning {
    fn new(tx: &Transaction, table: &Table, items: Option<&[SelectItem]>) -> Result<Self> {
        let columns = items
            .map(|items| {
                let mut columns = Vec::new();
                for item in items {
                    match item {
                        SelectItem::Wildcard(options)
                            if options == &ast::WildcardAdditionalOptions::default() =>
                        {
                            columns.extend(table.columns.iter().map(|c| c.name.clone()));
                        }
                        SelectItem::UnnamedExpr(ast::Expr::Identifier(name)) => {
                            columns.push(ident(name));
                        }
                        _ => return Err(unsupported("RETURNING supports * and column names")),
                    }
                }
                if columns.iter().collect::<BTreeSet<_>>().len() != columns.len() {
                    return Err(Error::Validation("duplicate RETURNING column".into()));
                }
                for column in &columns {
                    tx.check_field(&table.name, column)?;
                }
                tx.readable_table(&table.name)?;
                Ok(columns)
            })
            .transpose()?;
        Ok(Self {
            table: table.name.clone(),
            columns,
            rows: Vec::new(),
            provenance: table.storage.provenance(),
        })
    }

    fn active(&self) -> bool {
        self.columns.is_some()
    }

    fn read(&mut self, tx: &mut Transaction, key: &Vec<Value>) -> Result<()> {
        if self.active() {
            // A row the caller may write but not read back is a denial, not an empty result.
            let row = tx.get(&self.table, key)?.ok_or(Error::Denied)?;
            self.provenance = self.provenance.union(row.provenance());
            self.rows.push(row);
        }
        Ok(())
    }

    fn finish(self, affected: u64) -> LabeledResult {
        LabeledResult {
            columns: self.columns.unwrap_or_default(),
            relation: Relation {
                rows: self.rows,
                provenance: self.provenance,
            },
            affected,
        }
    }
}

fn insert_rows(
    tx: &mut Transaction,
    insert: &ast::Insert,
    params: &[Datum],
) -> Result<LabeledResult> {
    if !insert.optimizer_hints.is_empty()
        || insert.or.is_some()
        || insert.ignore
        || insert.table_alias.is_some()
        || insert.overwrite
        || !insert.assignments.is_empty()
        || insert.partitioned.is_some()
        || !insert.after_columns.is_empty()
        || insert.output.is_some()
        || insert.replace_into
        || insert.priority.is_some()
        || insert.insert_alias.is_some()
        || insert.settings.is_some()
        || insert.format_clause.is_some()
        || insert.multi_table_insert_type.is_some()
        || !insert.multi_table_into_clauses.is_empty()
        || !insert.multi_table_when_clauses.is_empty()
        || insert.multi_table_else_clause.is_some()
    {
        return Err(unsupported("INSERT options"));
    }
    let ast::TableObject::TableName(name) = &insert.table else {
        return Err(unsupported("INSERT target"));
    };
    let name = table_name(tx, name)?;
    let table = tx.table(&name)?;
    let target_columns = if insert.columns.is_empty() {
        table
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect()
    } else {
        insert
            .columns
            .iter()
            .map(object_name)
            .collect::<Result<Vec<_>>>()?
    };
    if target_columns.iter().collect::<BTreeSet<_>>().len() != target_columns.len()
        || target_columns
            .iter()
            .any(|name| !table.columns.iter().any(|column| &column.name == name))
    {
        return Err(Error::Validation(
            "unknown or duplicate INSERT column".into(),
        ));
    }
    let source = insert
        .source
        .as_ref()
        .ok_or_else(|| unsupported("INSERT DEFAULT VALUES"))?;
    let mut relation = match source.body.as_ref() {
        SetExpr::Values(values) => {
            if source.with.is_some() || source.order_by.is_some() || source.limit_clause.is_some() {
                return Err(unsupported("VALUES modifiers"));
            }
            let scope = Scope::default();
            let mut binder = Binder::new(&scope, Some(tx), params);
            let expressions = values
                .rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|expr| binder.bind(expr))
                        .collect::<Result<Vec<_>>>()
                })
                .collect::<Result<Vec<_>>>()?;
            drop(binder);
            let mut rows = Vec::new();
            let mut bytes = 0;
            for expressions in expressions {
                tx.charge(1)?;
                if expressions.len() != target_columns.len() {
                    return Err(Error::Validation("INSERT arity".into()));
                }
                let mut row = LabeledRow::default();
                for (column, expression) in target_columns.iter().zip(expressions) {
                    row.fields.insert(
                        column.clone(),
                        tx.evaluate(&expression, &LabeledRow::default(), params)?,
                    );
                }
                push_row(tx, &mut rows, row, &mut bytes)?;
            }
            Relation {
                rows,
                provenance: Provenance::Durable,
            }
        }
        SetExpr::Select(_) | SetExpr::SetOperation { .. } | SetExpr::Query(_) => {
            let result = select(tx, source, params, false)?;
            if result.columns.len() != target_columns.len() {
                return Err(Error::Validation("INSERT SELECT arity".into()));
            }
            let mut rows = Vec::new();
            for row in result.relation.rows {
                let fields = target_columns
                    .iter()
                    .zip(&result.columns)
                    .map(|(target, source)| {
                        let value = row
                            .fields
                            .get(source)
                            .cloned()
                            .ok_or_else(|| Error::Validation("missing source field".into()))?;
                        Ok((target.clone(), value))
                    })
                    .collect::<Result<_>>()?;
                rows.push(LabeledRow {
                    fields,
                    provenance: row.provenance.union(result.relation.provenance),
                });
            }
            Relation {
                rows,
                provenance: result.relation.provenance,
            }
        }
        _ => return Err(unsupported("INSERT source")),
    };
    tx.observe_control(relation.provenance);
    let mut returning = Returning::new(tx, &table, insert.returning.as_deref())?;
    let local = table
        .name
        .rsplit_once('.')
        .map_or(table.name.as_str(), |(_, local)| local);
    // ON CONFLICT is keyed on the primary key and decided by an authorized, tracked read.
    // None: plain insert. Some(None): DO NOTHING. Some(Some(..)): DO UPDATE assignments.
    let conflict = match &insert.on {
        None => None,
        Some(ast::OnInsert::OnConflict(ast::OnConflict {
            conflict_target: Some(ast::ConflictTarget::Columns(target)),
            action,
        })) if target.iter().map(ident).collect::<Vec<_>>() == table.primary_key => {
            Some(match action {
                ast::OnConflictAction::DoNothing => None,
                ast::OnConflictAction::DoUpdate(ast::DoUpdate {
                    assignments,
                    selection: None,
                }) => {
                    let scope = Scope::table(&table, local).merge(&Scope::derived(
                        "excluded",
                        table.columns.iter().map(|column| column.name.clone()),
                    ))?;
                    let mut binder = Binder::new(&scope, Some(tx), params);
                    let mut bound: Vec<(String, Expr)> = Vec::new();
                    for assignment in assignments {
                        let AssignmentTarget::ColumnName(target) = &assignment.target else {
                            return Err(unsupported("tuple UPDATE assignment"));
                        };
                        let column = assignment_name(target)?;
                        if !table.columns.iter().any(|c| c.name == column)
                            || bound.iter().any(|(name, _)| name == &column)
                        {
                            return Err(Error::Validation(
                                "unknown or duplicate ON CONFLICT assignment".into(),
                            ));
                        }
                        bound.push((column, binder.bind(&assignment.value)?));
                    }
                    Some(bound)
                }
                _ => return Err(unsupported("ON CONFLICT DO UPDATE ... WHERE")),
            })
        }
        _ => {
            return Err(unsupported(
                "ON CONFLICT requires the primary-key columns as its target",
            ));
        }
    };
    let mut affected = 0;
    for row in &mut relation.rows {
        tx.charge(1)?;
        row.provenance = row.provenance.union(relation.provenance);
        for column in &table.columns {
            row.fields
                .entry(column.name.clone())
                .or_insert_with(|| Datum::input(Value::Null));
        }
        let key: Key = table
            .primary_key
            .iter()
            .map(|column| row.fields[column].value().clone())
            .collect();
        if let Some(update) = &conflict
            && let Some(existing) = tx.get(&name, &key)?
        {
            let Some(assignments) = update else {
                continue;
            };
            let mut context = LabeledRow {
                fields: BTreeMap::new(),
                provenance: existing.provenance.union(row.provenance),
            };
            for (column, value) in existing.fields {
                context.fields.insert(format!("{local}.{column}"), value);
            }
            for (column, value) in &row.fields {
                context
                    .fields
                    .insert(format!("excluded.{column}"), value.clone());
            }
            let mut updated = LabeledRow {
                fields: BTreeMap::new(),
                provenance: context.provenance,
            };
            for (column, expression) in assignments {
                updated
                    .fields
                    .insert(column.clone(), tx.evaluate(expression, &context, params)?);
            }
            tx.patch_labeled(&name, &key, updated)?;
            returning.read(tx, &key)?;
            affected += 1;
            continue;
        }
        tx.insert_labeled(&name, row.clone())?;
        returning.read(tx, &key)?;
        affected += 1;
    }
    Ok(returning.finish(affected))
}

fn update_rows(
    tx: &mut Transaction,
    update: &ast::Update,
    params: &[Datum],
) -> Result<LabeledResult> {
    if !update.optimizer_hints.is_empty()
        || !update.table.joins.is_empty()
        || update.from.is_some()
        || update.output.is_some()
        || update.or.is_some()
        || !update.order_by.is_empty()
        || update.limit.is_some()
    {
        return Err(unsupported("UPDATE options or joins"));
    }
    let source = table_factor(tx, &update.table.relation)?;
    let mut held = Ctes::default();
    let mut extended = params.to_vec();
    let mut subqueries = Subqueries::new();
    let (predicate, assignments, correlated) = loop {
        let mut binder = Binder::new(&source.scope, Some(tx), &extended);
        binder.subqueries = Some(&subqueries);
        let predicate = update
            .selection
            .as_ref()
            .map(|expr| binder.bind(expr))
            .transpose()?;
        let mut assignments = Vec::new();
        for assignment in &update.assignments {
            let AssignmentTarget::ColumnName(name) = &assignment.target else {
                return Err(unsupported("tuple UPDATE assignment"));
            };
            let resolved = source.scope.resolve(&assignment_name(name)?, None)?;
            let column = resolved
                .strip_prefix(&format!("{}.", source.alias))
                .ok_or_else(|| Error::Validation("unknown UPDATE column".into()))?
                .to_string();
            if !source.table()?.columns.iter().any(|c| c.name == column) {
                return Err(Error::Validation("unknown UPDATE column".into()));
            }
            if assignments.iter().any(|(name, _)| name == &column) {
                return Err(Error::Validation("duplicate UPDATE assignment".into()));
            }
            assignments.push((column, binder.bind(&assignment.value)?));
        }
        let missing = std::mem::take(&mut binder.missing);
        let correlated = std::mem::take(&mut binder.correlated);
        drop(binder);
        if missing.is_empty() {
            break (predicate, assignments, correlated);
        }
        resolve_subqueries(
            tx,
            missing,
            params,
            &mut held,
            &mut subqueries,
            &mut extended,
            Some(&source.scope),
        )?;
    };
    let params = extended.as_slice();
    let access = correlated
        .is_empty()
        .then(|| access_path(&source, predicate.as_ref(), params, &[], &mut false))
        .flatten();
    let mut relation = load_sources(
        tx,
        std::slice::from_ref(&source),
        params,
        access.as_ref(),
        None,
        &[],
    )?;
    // Every correlated subquery is answered for every row before the first row changes,
    // so none of them observes this statement's own writes.
    let uses: Vec<_> = correlated.iter().collect();
    correlate(tx, &mut relation.rows, &uses, &source.scope, params, &held)?;
    tx.observe_control(relation.provenance);
    let mut returning = Returning::new(tx, source.table()?, update.returning.as_deref())?;
    let mut affected = 0;
    for mut row in relation.rows {
        tx.charge(1)?;
        if let Some(predicate) = &predicate {
            let result = tx.evaluate(predicate, &row, params)?;
            tx.observe_control(result.provenance());
            if !result.value().as_bool()? {
                continue;
            }
            row.provenance = row.provenance.union(result.provenance());
        }
        let mut updated = LabeledRow {
            fields: BTreeMap::new(),
            provenance: row.provenance.union(relation.provenance),
        };
        for (column, expression) in &assignments {
            updated
                .fields
                .insert(column.clone(), tx.evaluate(expression, &row, params)?);
        }
        let key = source
            .table()?
            .primary_key
            .iter()
            .map(|column| {
                row.fields
                    .get(&format!("{}.{}", source.alias, column))
                    .map(|datum| datum.value().clone())
                    .ok_or(Error::Denied)
            })
            .collect::<Result<_>>()?;
        tx.patch_labeled(&source.table()?.name, &key, updated)?;
        returning.read(tx, &key)?;
        affected += 1;
    }
    Ok(returning.finish(affected))
}

fn delete_rows(
    tx: &mut Transaction,
    delete: &ast::Delete,
    params: &[Datum],
) -> Result<LabeledResult> {
    if !delete.optimizer_hints.is_empty()
        || !delete.tables.is_empty()
        || delete.using.is_some()
        || delete.output.is_some()
        || !delete.order_by.is_empty()
        || delete.limit.is_some()
    {
        return Err(unsupported("DELETE options or joins"));
    }
    let (FromTable::WithFromKeyword(from) | FromTable::WithoutKeyword(from)) = &delete.from;
    let [from] = from.as_slice() else {
        return Err(unsupported("DELETE requires one table"));
    };
    if !from.joins.is_empty() {
        return Err(unsupported("DELETE joins"));
    }
    let source = table_factor(tx, &from.relation)?;
    let mut held = Ctes::default();
    let mut extended = params.to_vec();
    let mut subqueries = Subqueries::new();
    let (predicate, correlated) = loop {
        let mut binder = Binder::new(&source.scope, Some(tx), &extended);
        binder.subqueries = Some(&subqueries);
        let predicate = delete
            .selection
            .as_ref()
            .map(|expr| binder.bind(expr))
            .transpose()?;
        let missing = std::mem::take(&mut binder.missing);
        let correlated = std::mem::take(&mut binder.correlated);
        drop(binder);
        if missing.is_empty() {
            break (predicate, correlated);
        }
        resolve_subqueries(
            tx,
            missing,
            params,
            &mut held,
            &mut subqueries,
            &mut extended,
            Some(&source.scope),
        )?;
    };
    let params = extended.as_slice();
    let access = correlated
        .is_empty()
        .then(|| access_path(&source, predicate.as_ref(), params, &[], &mut false))
        .flatten();
    let mut relation = load_sources(
        tx,
        std::slice::from_ref(&source),
        params,
        access.as_ref(),
        None,
        &[],
    )?;
    // Every correlated subquery is answered for every row before the first row changes,
    // so none of them observes this statement's own writes.
    let uses: Vec<_> = correlated.iter().collect();
    correlate(tx, &mut relation.rows, &uses, &source.scope, params, &held)?;
    tx.observe_control(relation.provenance);
    let mut returning = Returning::new(tx, source.table()?, delete.returning.as_deref())?;
    let mut affected = 0;
    for row in relation.rows {
        tx.charge(1)?;
        let mut provenance = row.provenance.union(relation.provenance);
        if let Some(predicate) = &predicate {
            let value = tx.evaluate(predicate, &row, params)?;
            provenance = provenance.union(value.provenance());
            tx.observe_control(value.provenance());
            if !value.value().as_bool()? {
                continue;
            }
        }
        let key = source
            .table()?
            .primary_key
            .iter()
            .map(|column| {
                row.fields
                    .get(&format!("{}.{}", source.alias, column))
                    .map(|datum| datum.value().clone())
                    .ok_or(Error::Denied)
            })
            .collect::<Result<_>>()?;
        // The deleted image is read before removal; it is kept only if the delete applies.
        returning.read(tx, &key)?;
        if tx.delete_labeled(&source.table()?.name, &key, provenance)? {
            affected += 1;
        } else {
            returning.rows.pop();
        }
    }
    Ok(returning.finish(affected))
}

#[cfg(test)]
mod namespace_tests {
    use super::*;
    use db_core::{Column, Database, StoragePolicy};

    fn fixture() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path(), [61; 32]).unwrap();
        let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
        tx.create_namespace("analytics").unwrap();
        tx.create_namespace("Analytics").unwrap();
        for (table, value) in [
            ("items", "public"),
            ("analytics.items", "analytics"),
            ("Analytics.Items", "Quoted"),
            ("public_only", "no fallback"),
        ] {
            tx.create_table(Table::new(
                table,
                vec![
                    Column {
                        name: "id".into(),
                        data_type: db_core::DataType::Int,
                        nullable: false,
                    },
                    Column {
                        name: "value".into(),
                        data_type: db_core::DataType::Text,
                        nullable: false,
                    },
                ],
                vec!["id".into()],
                StoragePolicy::Durable,
            ))
            .unwrap();
            tx.insert(
                table,
                BTreeMap::from([
                    ("id".into(), Value::Int(1)),
                    ("value".into(), Value::Text(value.into())),
                ]),
            )
            .unwrap();
        }
        tx.commit("fixture").unwrap();
        (dir, db)
    }

    #[test]
    fn selected_namespace_routes_all_dml_once_without_public_fallback() {
        let (_dir, db) = fixture();
        let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
        tx.set_namespace("analytics").unwrap();
        assert_eq!(
            crate::execute(&mut tx, "SELECT value FROM items", &[])
                .unwrap()
                .rows,
            vec![vec![Value::Text("analytics".into())]]
        );
        assert_eq!(
            crate::execute(&mut tx, "SELECT value FROM public.items", &[])
                .unwrap()
                .rows,
            vec![vec![Value::Text("public".into())]]
        );
        crate::execute(
            &mut tx,
            "INSERT INTO items VALUES ($1,$2)",
            &[Value::Int(2), Value::Text("literal analytics.items".into())],
        )
        .unwrap();
        crate::execute(
            &mut tx,
            "UPDATE analytics.items SET analytics.items.value = $1 WHERE items.id = $2",
            &[Value::Text("changed".into()), Value::Int(2)],
        )
        .unwrap();
        assert_eq!(
            crate::execute(
                &mut tx,
                "DELETE FROM items WHERE analytics.items.id = 1",
                &[]
            )
            .unwrap()
            .affected,
            1
        );
        tx.commit("namespaced-dml").unwrap();
        let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
        assert_eq!(
            crate::execute(&mut tx, "SELECT value FROM items", &[])
                .unwrap()
                .rows,
            vec![vec![Value::Text("public".into())]]
        );
        assert_eq!(
            crate::execute(&mut tx, "SELECT id, value FROM analytics.items", &[])
                .unwrap()
                .rows,
            vec![vec![Value::Int(2), Value::Text("changed".into())]]
        );
        tx.set_namespace("analytics").unwrap();
        assert_eq!(
            crate::execute(&mut tx, "SELECT * FROM public_only", &[]).unwrap_err(),
            Error::NotFound
        );
    }

    #[test]
    fn qualified_columns_wildcards_and_explicit_aliases_keep_local_bindings() {
        let (_dir, db) = fixture();
        let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
        assert_eq!(
            crate::execute(
                &mut tx,
                "SELECT analytics.items.id, items.value FROM analytics.items",
                &[]
            )
            .unwrap()
            .rows,
            vec![vec![Value::Int(1), Value::Text("analytics".into())]]
        );
        assert_eq!(
            crate::execute(
                &mut tx,
                "SELECT analytics.items.* FROM analytics.items",
                &[]
            )
            .unwrap()
            .rows,
            vec![vec![Value::Int(1), Value::Text("analytics".into())]]
        );
        assert_eq!(
            crate::execute(&mut tx, "SELECT public.items.* FROM public.items", &[])
                .unwrap()
                .rows,
            vec![vec![Value::Int(1), Value::Text("public".into())]]
        );
        assert_eq!(
            crate::execute(
                &mut tx,
                "SELECT a.*, p.value FROM analytics.items a JOIN public.items p ON a.id = p.id",
                &[]
            )
            .unwrap()
            .rows,
            vec![vec![
                Value::Int(1),
                Value::Text("analytics".into()),
                Value::Text("public".into())
            ]]
        );
        assert!(
            crate::execute(
                &mut tx,
                "SELECT analytics.items.id FROM analytics.items AS a",
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn quoted_case_literals_and_parameters_are_preserved_while_cross_database_names_reject() {
        let (_dir, db) = fixture();
        let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
        assert_eq!(crate::execute(&mut tx,"SELECT \"Analytics\".\"Items\".value, $1, 'analytics.items' FROM \"Analytics\".\"Items\"",&[Value::Text("Exact VALUE".into())]).unwrap().rows,vec![vec![Value::Text("Quoted".into()),Value::Text("Exact VALUE".into()),Value::Text("analytics.items".into())]]);
        for query in [
            "SELECT * FROM db.analytics.items",
            "SELECT * FROM \"analytics.items\"",
            "SELECT \"analytics.items.id\" FROM analytics.items",
            "SELECT db.analytics.items.* FROM analytics.items",
        ] {
            assert!(matches!(
                crate::execute(
                    &mut db.begin(&db.admin_session("tenant")).unwrap(),
                    query,
                    &[]
                ),
                Err(Error::Unsupported(_))
            ));
        }
    }

    #[test]
    fn create_schema_accepts_only_plain_names_without_modifiers() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path(), [62; 32]).unwrap();
        let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
        crate::execute(&mut tx, "CREATE SCHEMA reports", &[]).unwrap();
        assert!(tx.namespace_names().unwrap().contains(&"reports".into()));
        for query in [
            "CREATE SCHEMA IF NOT EXISTS reports",
            "CREATE SCHEMA reports AUTHORIZATION another",
            "CREATE SCHEMA db.reports",
        ] {
            assert!(
                crate::execute(
                    &mut db.begin(&db.admin_session("tenant")).unwrap(),
                    query,
                    &[]
                )
                .is_err()
            );
        }
    }

    #[test]
    fn namespace_qualifiers_keep_canonical_resource_and_field_authorization() {
        let (_dir, db) = fixture();
        let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
        tx.grant(
            "reader",
            "tenant",
            "analytics.items",
            db_core::AccessPolicy {
                read: true,
                denied_fields: BTreeSet::from(["value".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        tx.commit("scoped-grant").unwrap();
        let reader = db.session("reader", "tenant");
        let mut tx = db.begin(&reader).unwrap();
        tx.set_namespace("analytics").unwrap();
        assert_eq!(
            crate::execute(&mut tx, "SELECT analytics.items.id FROM items", &[])
                .unwrap()
                .rows,
            vec![vec![Value::Int(1)]]
        );
        for query in [
            "SELECT analytics.items.value FROM analytics.items",
            "SELECT public.items.id FROM public.items",
            "SELECT analytics.items.* FROM analytics.items",
        ] {
            assert_eq!(
                crate::execute(&mut db.begin(&reader).unwrap(), query, &[]).unwrap_err(),
                Error::Denied
            );
        }
    }
}
