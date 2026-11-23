//! Query descriptions to parameterized SQL. Values only ever travel as parameters.
use crate::{Filter, JsonKind, Op, OrmError, Quantifier, Result, TextMode};
use db_core::Value;
use db_schema::{Model, Relation, Schema};

/// The engine bounds an IN list at 1,024 values.
pub(crate) const MAX_IN: usize = 1000;
const MAX_RELATION_DEPTH: usize = 8;

pub(crate) fn invalid<T>(message: impl Into<String>) -> Result<T> {
    Err(OrmError::Invalid(message.into()))
}
/// Schema names are ASCII identifiers, so quoting only preserves case.
pub(crate) fn quote(name: &str) -> String {
    format!("\"{name}\"")
}
pub(crate) fn table(model: &Model) -> String {
    if model.namespace == "public" {
        quote(&model.table)
    } else {
        format!("{}.{}", quote(&model.namespace), quote(&model.table))
    }
}
pub(crate) fn find_model<'a>(schema: &'a Schema, name: &str) -> Result<&'a Model> {
    schema
        .model(name)
        .map_or_else(|| invalid(format!("unknown model `{name}`")), Ok)
}
/// `alias."column"`, or the bare quoted column when there is no alias.
pub(crate) fn column(model: &Model, alias: &str, field: &str) -> Result<String> {
    let Some(scalar) = model.scalar(field) else {
        return invalid(format!("`{}` has no scalar field `{field}`", model.name));
    };
    Ok(if alias.is_empty() {
        quote(&scalar.column)
    } else {
        format!("{alias}.{}", quote(&scalar.column))
    })
}

/// How a relation field joins its model to the target.
pub(crate) struct Link<'a> {
    pub target: &'a Model,
    /// Fields on the model that declares the relation field.
    pub local: Vec<String>,
    /// Matching fields on the target.
    pub remote: Vec<String>,
    pub owns_key: bool,
    pub many: bool,
    /// Whether the foreign key may be set to NULL.
    pub nullable: bool,
}
pub(crate) fn link<'a>(schema: &'a Schema, model: &Model, relation: &str) -> Result<Link<'a>> {
    let Some((_, r)) = model.relations().find(|(name, _)| *name == relation) else {
        return invalid(format!("`{}` has no relation `{relation}`", model.name));
    };
    let target = find_model(schema, &r.model)?;
    let optional = |r: &Relation| r.arity == db_schema::Arity::Optional;
    if r.owns_key() {
        return Ok(Link {
            target,
            local: r.fields.clone(),
            remote: r.references.clone(),
            owns_key: true,
            many: false,
            nullable: optional(r),
        });
    }
    let Some((_, owner)) = schema.owner(model, r) else {
        return invalid(format!("relation `{relation}` has no owning side"));
    };
    Ok(Link {
        target,
        local: owner.references.clone(),
        remote: owner.fields.clone(),
        owns_key: false,
        many: r.arity == db_schema::Arity::Many,
        nullable: optional(owner),
    })
}

pub(crate) struct Builder<'a> {
    pub schema: &'a Schema,
    pub params: Vec<Value>,
}
impl<'a> Builder<'a> {
    pub fn new(schema: &'a Schema) -> Self {
        Self {
            schema,
            params: Vec::new(),
        }
    }
    pub fn bind(&mut self, value: Value) -> String {
        self.params.push(value);
        format!("${}", self.params.len())
    }
    pub fn filter(
        &mut self,
        model: &Model,
        alias: &str,
        filter: &Filter,
        depth: usize,
    ) -> Result<String> {
        Ok(match filter {
            Filter::And(parts) | Filter::Or(parts) => {
                let (joiner, empty) = if matches!(filter, Filter::And(_)) {
                    (" AND ", "1 = 1")
                } else {
                    (" OR ", "1 = 0")
                };
                if parts.is_empty() {
                    return Ok(empty.into());
                }
                let parts = parts
                    .iter()
                    .map(|part| self.filter(model, alias, part, depth))
                    .collect::<Result<Vec<_>>>()?;
                format!("({})", parts.join(joiner))
            }
            Filter::Not(inner) => format!("NOT ({})", self.filter(model, alias, inner, depth)?),
            Filter::Json {
                field,
                path,
                kind,
                op,
                value,
            } => {
                let column = column(model, alias, field)?;
                // The path is written into the statement, so every name must be a member the
                // schema declares.
                let mut at = model.scalar(field).map(|s| &s.ty);
                for name in path {
                    let member = match at {
                        Some(db_schema::Type::Composite(ty)) => self
                            .schema
                            .type_def(ty)
                            .and_then(|t| t.fields.iter().find(|f| &f.name == name)),
                        _ => None,
                    };
                    let Some(member) = member else {
                        return invalid(format!("`{field}` has no member `{}`", path.join(".")));
                    };
                    at = Some(&member.ty);
                }
                if path.is_empty() {
                    return invalid(format!("`{field}`: a member filter needs a path"));
                }
                let returning = match kind {
                    JsonKind::Bool => " RETURNING BOOLEAN",
                    JsonKind::Int => " RETURNING INTEGER",
                    JsonKind::Text => " RETURNING TEXT",
                    JsonKind::Number => "",
                };
                let column = format!("JSON_VALUE({column}, '$.{}'{returning})", path.join("."));
                // A JSON number is read as an integer or an exact decimal; a float compares
                // with neither, so the member is cast.
                let column = match kind {
                    JsonKind::Number => format!("CAST({column} AS DOUBLE)"),
                    _ => column,
                };
                match (op, value) {
                    (Op::Eq, Value::Null) => format!("{column} IS NULL"),
                    (Op::Ne, Value::Null) => format!("{column} IS NOT NULL"),
                    (_, Value::Null) => {
                        return invalid(format!("`{field}`: only equality compares with NULL"));
                    }
                    _ => {
                        let sign = match op {
                            Op::Eq => "=",
                            Op::Ne => "<>",
                            Op::Lt => "<",
                            Op::Le => "<=",
                            Op::Gt => ">",
                            Op::Ge => ">=",
                        };
                        format!("{column} {sign} {}", self.bind(value.clone()))
                    }
                }
            }
            Filter::Compare { field, op, value } => {
                let column = column(model, alias, field)?;
                match (op, value) {
                    (Op::Eq, Value::Null) => format!("{column} IS NULL"),
                    (Op::Ne, Value::Null) => format!("{column} IS NOT NULL"),
                    (_, Value::Null) => {
                        return invalid(format!("`{field}`: only equality compares with NULL"));
                    }
                    _ => {
                        let sign = match op {
                            Op::Eq => "=",
                            Op::Ne => "<>",
                            Op::Lt => "<",
                            Op::Le => "<=",
                            Op::Gt => ">",
                            Op::Ge => ">=",
                        };
                        format!("{column} {sign} {}", self.bind(value.clone()))
                    }
                }
            }
            Filter::In {
                field,
                values,
                negated,
            } => {
                let column = column(model, alias, field)?;
                if values.len() > MAX_IN {
                    return invalid(format!(
                        "`{field}`: an IN list holds at most {MAX_IN} values"
                    ));
                }
                if values.is_empty() {
                    return Ok(if *negated { "1 = 1" } else { "1 = 0" }.into());
                }
                let list: Vec<String> = values.iter().map(|v| self.bind(v.clone())).collect();
                format!(
                    "{column} {}IN ({})",
                    if *negated { "NOT " } else { "" },
                    list.join(", ")
                )
            }
            Filter::Text {
                field,
                mode,
                text,
                insensitive,
            } => {
                let column = column(model, alias, field)?;
                let mut escaped = String::new();
                for c in text.chars() {
                    if matches!(c, '!' | '%' | '_') {
                        escaped.push('!');
                    }
                    escaped.push(c);
                }
                let pattern = match mode {
                    TextMode::Contains => format!("%{escaped}%"),
                    TextMode::StartsWith => format!("{escaped}%"),
                    TextMode::EndsWith => format!("%{escaped}"),
                };
                let like = if *insensitive { "ILIKE" } else { "LIKE" };
                format!(
                    "{column} {like} {} ESCAPE '!'",
                    self.bind(Value::Text(pattern))
                )
            }
            Filter::Relation {
                relation,
                quantifier,
                filter,
            } => {
                if depth >= MAX_RELATION_DEPTH {
                    return invalid("relation filters nest at most 8 deep");
                }
                let link = link(self.schema, model, relation)?;
                let inner = format!("t{}", depth + 1);
                let mut conditions = link
                    .local
                    .iter()
                    .zip(&link.remote)
                    .map(|(local, remote)| {
                        Ok(format!(
                            "{} = {}",
                            column(link.target, &inner, remote)?,
                            column(model, alias, local)?
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?;
                if let Some(filter) = filter {
                    let condition = self.filter(link.target, &inner, filter, depth + 1)?;
                    conditions.push(if *quantifier == Quantifier::Every {
                        format!("NOT ({condition})")
                    } else {
                        condition
                    });
                } else if *quantifier == Quantifier::Every {
                    // Every related row satisfies an absent condition.
                    return Ok("1 = 1".into());
                }
                let exists = matches!(quantifier, Quantifier::Some | Quantifier::Is);
                format!(
                    "{}EXISTS (SELECT {} FROM {} AS {inner} WHERE {})",
                    if exists { "" } else { "NOT " },
                    column(link.target, &inner, &link.target.primary_key[0])?,
                    table(link.target),
                    conditions.join(" AND ")
                )
            }
        })
    }
}

pub(crate) fn has_relation(filter: &Filter) -> bool {
    match filter {
        Filter::And(parts) | Filter::Or(parts) => parts.iter().any(has_relation),
        Filter::Not(inner) => has_relation(inner),
        Filter::Relation { .. } => true,
        _ => false,
    }
}
