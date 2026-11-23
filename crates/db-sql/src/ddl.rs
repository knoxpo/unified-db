use db_core::{
    Column, DataType, Error, Expr, ForeignKey, IndexState, JsonPathIndex, OrderedIndex, Result,
    StoragePolicy, Table, Transaction, Value,
};
use sqlparser::ast::{
    self, ColumnOption, ExactNumberInfo, SqlOption, TableConstraint,
    helpers::stmt_create_table::CreateTableBuilder,
};

use crate::{
    bind::{Binder, Scope, ident, object_name, table_name},
    unsupported,
};

pub(crate) fn create_table(tx: &mut Transaction, create: &ast::CreateTable) -> Result<()> {
    create_table_with_schemas(tx, create, &std::collections::BTreeMap::new())
}

pub(crate) fn create_table_with_schemas(
    tx: &mut Transaction,
    create: &ast::CreateTable,
    schemas: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<()> {
    let allowed = CreateTableBuilder::new(create.name.clone())
        .columns(create.columns.clone())
        .constraints(create.constraints.clone())
        .table_options(create.table_options.clone())
        .build();
    if allowed.to_string() != create.to_string() {
        return Err(unsupported(
            "CREATE TABLE modifiers; only columns, constraints, and WITH(STORAGE=...) are supported",
        ));
    }
    let storage = match &create.table_options {
        ast::CreateTableOptions::None => StoragePolicy::Durable,
        ast::CreateTableOptions::With(options) => {
            let [SqlOption::KeyValue { key, value }] = options.as_slice() else {
                return Err(unsupported("only one STORAGE option is supported"));
            };
            if !key.value.eq_ignore_ascii_case("STORAGE") {
                return Err(unsupported("table option"));
            }
            match value.to_string().trim_matches('\'').to_uppercase().as_str() {
                "DURABLE" => StoragePolicy::Durable,
                "MEMORY_ONLY" => StoragePolicy::MemoryOnly,
                _ => return Err(unsupported("storage policy")),
            }
        }
        _ => return Err(unsupported("table options")),
    };
    let name = table_name(tx, &create.name)?;
    let column_names: Vec<_> = create
        .columns
        .iter()
        .map(|column| ident(&column.name))
        .collect();
    let scope = Scope::raw(column_names.clone());
    let mut binder = Binder::new(&scope, None, &[]);
    binder.raw_columns = true;
    let mut columns = Vec::new();
    let mut primary = Vec::new();
    let mut unique = Vec::new();
    let mut foreign_keys = Vec::new();
    let mut checks = Vec::new();
    for column in &create.columns {
        let column_name = ident(&column.name);
        if columns.iter().any(|c: &Column| c.name == column_name) {
            return Err(Error::Validation("duplicate column".into()));
        }
        let mut nullable = true;
        let mut nullability = None;
        for option in &column.options {
            match &option.option {
                ColumnOption::Null | ColumnOption::NotNull => {
                    let value = matches!(option.option, ColumnOption::Null);
                    if nullability.replace(value).is_some() {
                        return Err(Error::Validation("duplicate nullability".into()));
                    }
                    nullable = value;
                }
                ColumnOption::PrimaryKey(pk) => {
                    validate_primary(pk)?;
                    if !primary.is_empty() {
                        return Err(Error::Validation("multiple primary keys".into()));
                    }
                    primary.push(column_name.clone());
                    nullable = false;
                }
                ColumnOption::Unique(u) => {
                    validate_unique(u)?;
                    unique.push(vec![column_name.clone()]);
                }
                ColumnOption::ForeignKey(fk) => {
                    let mut fk = foreign_key(tx, fk)?;
                    fk.columns = vec![column_name.clone()];
                    foreign_keys.push(fk);
                }
                ColumnOption::Check(check) => {
                    validate_check(check)?;
                    checks.push(binder.bind(&check.expr)?);
                }
                _ => return Err(unsupported("column option")),
            }
        }
        let data_type = if let Some(schema) = schemas.get(&column_name) {
            if column.data_type != ast::DataType::JSON {
                return Err(Error::Validation("schema binding requires JSON".into()));
            }
            DataType::Json {
                schema: Some(schema.clone()),
            }
        } else {
            column_type(&column.data_type, tx)?
        };
        columns.push(Column {
            name: column_name,
            data_type,
            nullable,
        });
    }
    for constraint in &create.constraints {
        match constraint {
            TableConstraint::PrimaryKey(pk) => {
                validate_primary(pk)?;
                if !primary.is_empty() {
                    return Err(Error::Validation("multiple primary keys".into()));
                }
                primary = index_columns(&pk.columns)?;
            }
            TableConstraint::Unique(u) => {
                validate_unique(u)?;
                unique.push(index_columns(&u.columns)?);
            }
            TableConstraint::ForeignKey(fk) => foreign_keys.push(foreign_key(tx, fk)?),
            TableConstraint::Check(check) => {
                validate_check(check)?;
                checks.push(binder.bind(&check.expr)?);
            }
            _ => return Err(unsupported("table constraint")),
        }
    }
    if primary.is_empty() {
        return Err(Error::Validation(
            "an explicit primary key is required".into(),
        ));
    }
    for column in &mut columns {
        if primary.contains(&column.name) {
            column.nullable = false;
        }
    }
    let mut table = Table::new(name, columns, primary, storage);
    table.unique = unique;
    table.foreign_keys = foreign_keys;
    table.checks = checks;
    tx.create_table(table)
}

pub(crate) fn validate_primary(pk: &ast::PrimaryKeyConstraint) -> Result<()> {
    if pk.index_type.is_some()
        || !pk.index_options.is_empty()
        || !pk.include.is_empty()
        || pk.characteristics.is_some()
    {
        return Err(unsupported("primary key options"));
    }
    Ok(())
}

fn validate_unique(unique: &ast::UniqueConstraint) -> Result<()> {
    if unique.index_type.is_some()
        || !unique.index_options.is_empty()
        || !unique.include.is_empty()
        || unique.characteristics.is_some()
        || matches!(unique.nulls_distinct, ast::NullsDistinctOption::NotDistinct)
    {
        return Err(unsupported("unique constraint options"));
    }
    Ok(())
}

fn validate_check(check: &ast::CheckConstraint) -> Result<()> {
    if check.no_inherit || check.enforced == Some(false) {
        return Err(unsupported("CHECK options"));
    }
    Ok(())
}

fn foreign_key(tx: &Transaction, fk: &ast::ForeignKeyConstraint) -> Result<ForeignKey> {
    if fk.characteristics.is_some()
        || fk.match_kind.is_some()
        || fk.on_update.as_ref().is_some_and(|action| {
            !matches!(
                action,
                ast::ReferentialAction::Restrict | ast::ReferentialAction::NoAction
            )
        })
    {
        return Err(unsupported(
            "only immediate foreign keys with ON DELETE RESTRICT, CASCADE or SET NULL and ON UPDATE RESTRICT are supported",
        ));
    }
    if fk.referred_columns.is_empty() {
        return Err(unsupported("foreign keys must name referenced columns"));
    }
    let on_delete = match fk.on_delete {
        None | Some(ast::ReferentialAction::Restrict | ast::ReferentialAction::NoAction) => {
            db_core::ReferentialAction::Restrict
        }
        Some(ast::ReferentialAction::Cascade) => db_core::ReferentialAction::Cascade,
        Some(ast::ReferentialAction::SetNull) => db_core::ReferentialAction::SetNull,
        Some(ast::ReferentialAction::SetDefault) => {
            return Err(unsupported("ON DELETE SET DEFAULT"));
        }
    };
    Ok(ForeignKey {
        on_delete,
        columns: fk.columns.iter().map(ident).collect(),
        parent_table: table_name(tx, &fk.foreign_table)?,
        parent_columns: fk.referred_columns.iter().map(ident).collect(),
    })
}

pub(crate) fn index_columns(columns: &[ast::IndexColumn]) -> Result<Vec<String>> {
    columns
        .iter()
        .map(|column| {
            if column.operator_class.is_some()
                || column.column.options.sort.is_some()
                || column.column.options.nulls_first.is_some()
                || column.column.with_fill.is_some()
            {
                return Err(unsupported("index column options"));
            }
            let ast::Expr::Identifier(name) = &column.column.expr else {
                return Err(unsupported("index expressions"));
            };
            Ok(ident(name))
        })
        .collect()
}

pub(crate) fn create_index(tx: &mut Transaction, create: &ast::CreateIndex) -> Result<()> {
    if create.concurrently
        || create.r#async
        || create.if_not_exists
        || !create.include.is_empty()
        || create.nulls_distinct == Some(false)
        || !create.with.is_empty()
        || create.predicate.is_some()
        || !create.index_options.is_empty()
        || !create.alter_options.is_empty()
        || create
            .using
            .as_ref()
            .is_some_and(|kind| kind.to_string().to_uppercase() != "BTREE")
    {
        return Err(unsupported(
            "index option; preview uses blocking ordered indexes",
        ));
    }
    let name = object_name(
        create
            .name
            .as_ref()
            .ok_or_else(|| Error::Validation("index name required".into()))?,
    )?;
    let table = table_name(tx, &create.table_name)?;
    if let [column] = create.columns.as_slice()
        && let ast::Expr::Function(function) = &column.column.expr
        && object_name(&function.name)?.eq_ignore_ascii_case("JSON_VALUE")
    {
        if create.unique
            || column.operator_class.is_some()
            || column.column.options.sort.is_some()
            || column.column.options.nulls_first.is_some()
            || column.column.with_fill.is_some()
        {
            return Err(unsupported("JSON path index options"));
        }
        let descriptor = tx.table(&table)?;
        let scope = Scope::raw(descriptor.columns.iter().map(|column| column.name.clone()));
        let expression = Binder::new(&scope, None, &[]).bind(&column.column.expr)?;
        let Expr::Call { args, .. } = expression else {
            unreachable!()
        };
        let [
            Expr::Column(field),
            Expr::Literal(Value::Text(path)),
            Expr::Literal(Value::Text(kind)),
        ] = args.as_slice()
        else {
            return Err(unsupported(
                "JSON path index requires a column, literal path, and RETURNING type",
            ));
        };
        let data_type = match kind.to_ascii_uppercase().as_str() {
            "INT" | "INTEGER" | "BIGINT" => DataType::Int,
            "TEXT" | "VARCHAR" => DataType::Text,
            "BOOL" | "BOOLEAN" => DataType::Bool,
            _ => return Err(unsupported("JSON path index scalar type")),
        };
        return tx.create_json_index(
            &table,
            JsonPathIndex {
                name,
                field: field.clone(),
                path: path.clone(),
                data_type,
                state: IndexState::Ready,
            },
        );
    }
    tx.create_index(
        &table,
        OrderedIndex {
            name,
            columns: index_columns(&create.columns)?,
            unique: create.unique,
            state: IndexState::Ready,
        },
    )
}

pub(crate) fn data_type(kind: &ast::DataType) -> Result<DataType> {
    use ast::DataType as S;
    Ok(match kind {
        S::Bool | S::Boolean => DataType::Bool,
        S::Int(None) | S::Integer(None) | S::BigInt(None) | S::SmallInt(None) => DataType::Int,
        S::Decimal(info) | S::Numeric(info) | S::Dec(info) => {
            let (precision, scale) = match info {
                ExactNumberInfo::Precision(p) => (*p, 0),
                ExactNumberInfo::PrecisionAndScale(p, s) => (*p, *s),
                ExactNumberInfo::None => {
                    return Err(Error::Validation(
                        "DECIMAL requires explicit precision and scale".into(),
                    ));
                }
            };
            if precision == 0 || precision > 38 || scale < 0 || scale as u64 > precision {
                return Err(Error::Validation("invalid DECIMAL precision/scale".into()));
            }
            DataType::Decimal {
                precision: precision as u8,
                scale: scale as u8,
            }
        }
        S::Double(ExactNumberInfo::None)
        | S::DoublePrecision
        | S::Float(ExactNumberInfo::None)
        | S::Real => DataType::Float,
        S::Text | S::Varchar(None) => DataType::Text,
        // A length limit is text with a check, counted in characters.
        S::Varchar(Some(ast::CharacterLength::IntegerLength { length, unit: None }))
        | S::CharacterVarying(Some(ast::CharacterLength::IntegerLength { length, unit: None }))
        | S::CharVarying(Some(ast::CharacterLength::IntegerLength { length, unit: None })) => {
            let limit = i64::try_from(*length)
                .ok()
                .filter(|limit| *limit >= 1)
                .ok_or_else(|| Error::Validation("VARCHAR length".into()))?;
            DataType::Domain {
                name: format!("varchar_{limit}"),
                base: Box::new(DataType::Text),
                check: Some(Box::new(Expr::Binary {
                    left: Box::new(Expr::Call {
                        name: "LENGTH".into(),
                        args: vec![Expr::Column("value".into())],
                    }),
                    op: db_core::BinaryOp::Le,
                    right: Box::new(Expr::Literal(Value::Int(limit))),
                })),
                round: None,
            }
        }
        S::Date => DataType::Date,
        // Microseconds are the only precision stored.
        S::Time(None | Some(6), ast::TimezoneInfo::None) => DataType::Time,
        // Fewer digits: the same type, rounded on assignment and cast by the core.
        S::Time(Some(digits @ 0..=5), ast::TimezoneInfo::None) => DataType::Domain {
            name: format!("time_{digits}"),
            base: Box::new(DataType::Time),
            check: None,
            round: Some(*digits as u8),
        },
        S::Timestamp(Some(digits @ 0..=5), _) => DataType::Domain {
            name: format!("timestamp_{digits}"),
            base: Box::new(DataType::Timestamp),
            check: None,
            round: Some(*digits as u8),
        },
        S::Bytea | S::Binary(None) => DataType::Bytes,
        S::Uuid => DataType::Uuid,
        S::Timestamp(None | Some(6), _) => DataType::Timestamp,
        S::Interval {
            fields: None,
            precision: None,
        } => DataType::Interval,
        S::JSON | S::JSONB => DataType::Json { schema: None },
        S::Array(
            ast::ArrayElemTypeDef::AngleBracket(base)
            | ast::ArrayElemTypeDef::SquareBracket(base, None)
            | ast::ArrayElemTypeDef::Qualified(base, None)
            | ast::ArrayElemTypeDef::Parenthesis(base),
        ) => DataType::Array(Box::new(data_type(base)?)),
        S::Enum(members, None) => DataType::Enum(
            members
                .iter()
                .map(|member| match member {
                    ast::EnumMember::Name(name) => Ok(name.clone()),
                    _ => Err(unsupported("explicit enum integer discriminants")),
                })
                .collect::<Result<_>>()?,
        ),
        _ => {
            return Err(unsupported(
                "SQL data type; native typed parameters support additional core types",
            ));
        }
    })
}

pub(crate) fn column_type(kind: &ast::DataType, tx: &Transaction) -> Result<DataType> {
    match kind {
        ast::DataType::Custom(name, modifiers) if modifiers.is_empty() => {
            let name = object_name(name)?;
            if name.eq_ignore_ascii_case("OBJECT_STORAGE") {
                Ok(DataType::ObjectStorage { connection: None })
            } else {
                tx.named_type(&name)
            }
        }
        ast::DataType::Array(
            ast::ArrayElemTypeDef::AngleBracket(base)
            | ast::ArrayElemTypeDef::SquareBracket(base, None)
            | ast::ArrayElemTypeDef::Qualified(base, None)
            | ast::ArrayElemTypeDef::Parenthesis(base),
        ) => Ok(DataType::Array(Box::new(column_type(base, tx)?))),
        _ => data_type(kind),
    }
}

#[cfg(test)]
mod namespace_tests {
    use super::*;
    use db_core::Database;
    fn table(tx: &mut Transaction, source: &str) -> Result<()> {
        let ast::Statement::CreateTable(statement) = crate::parse(source)? else {
            panic!("CREATE TABLE fixture")
        };
        create_table(tx, &statement)
    }
    fn index(tx: &mut Transaction, source: &str) -> Result<()> {
        let ast::Statement::CreateIndex(statement) = crate::parse(source)? else {
            panic!("CREATE INDEX fixture")
        };
        create_index(tx, &statement)
    }
    #[test]
    fn ddl_targets_and_foreign_keys_resolve_in_the_selected_namespace() {
        let directory = tempfile::tempdir().unwrap();
        let db = Database::open(directory.path(), [24; 32]).unwrap();
        let admin = db.admin_session("tenant");
        let mut tx = db.begin(&admin).unwrap();
        tx.create_namespace("analytics").unwrap();
        table(&mut tx, "CREATE TABLE parents (id INTEGER PRIMARY KEY)").unwrap();
        tx.commit("public").unwrap();
        let mut tx = db.begin(&admin).unwrap();
        tx.set_namespace("analytics").unwrap();
        table(&mut tx, "CREATE TABLE parents (id INTEGER PRIMARY KEY)").unwrap();
        table(&mut tx,"CREATE TABLE children (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parents(id), FOREIGN KEY(id) REFERENCES public.parents(id))").unwrap();
        table(
            &mut tx,
            "CREATE TABLE \"analytics\".\"CaseKept\" (id INTEGER PRIMARY KEY)",
        )
        .unwrap();
        table(
            &mut tx,
            "CREATE TABLE public.only_public (id INTEGER PRIMARY KEY)",
        )
        .unwrap();
        index(
            &mut tx,
            "CREATE INDEX parent_lookup ON children (parent_id)",
        )
        .unwrap();
        index(
            &mut tx,
            "CREATE INDEX child_lookup ON analytics.children (id)",
        )
        .unwrap();
        let child = tx.table("analytics.children").unwrap();
        assert_eq!(child.namespace, "analytics");
        assert_eq!(child.foreign_keys[0].parent_table, "analytics.parents");
        assert_eq!(child.foreign_keys[1].parent_table, "parents");
        assert_eq!(child.indexes[0].name, "parent_lookup");
        assert_eq!(child.indexes[0].columns, vec!["parent_id"]);
        assert!(tx.table("analytics.CaseKept").is_ok());
        assert_eq!(tx.table("only_public").unwrap().namespace, "public");
        assert!(tx.table("analytics.only_public").is_err());
        tx.commit("analytics").unwrap();
        for source in [
            "CREATE TABLE absent.items (id INTEGER PRIMARY KEY)",
            "CREATE TABLE database.analytics.items (id INTEGER PRIMARY KEY)",
            "CREATE TABLE \"analytics.smuggled\" (id INTEGER PRIMARY KEY)",
            "CREATE TABLE analytics.bad_columns (\"column.path\" INTEGER PRIMARY KEY)",
        ] {
            let mut tx = db.begin(&admin).unwrap();
            tx.set_namespace("analytics").unwrap();
            assert!(table(&mut tx, source).is_err(), "{source}");
            tx.rollback().unwrap();
        }
        let mut tx = db.begin(&admin).unwrap();
        assert!(
            index(
                &mut tx,
                "CREATE INDEX qualified.index_name ON analytics.children (id)"
            )
            .is_err()
        );
    }
}
