//! What a declaration needs from the schema it was declared in, so that importing it brings
//! along everything required for it to be valid in the importing file.

use crate::ir::{FieldKind, Model, Role, Type, TypeDef};
use crate::logic::Expr;
use std::collections::BTreeSet;

/// Names a declaration refers to: enums, types, models, roles and routines, by name, and
/// whether it reads `auth`.
#[derive(Default)]
pub(crate) struct Needs {
    pub names: BTreeSet<String>,
    pub routines: BTreeSet<String>,
    pub auth: bool,
}

impl Needs {
    fn ty(&mut self, ty: &Type) {
        match ty {
            Type::Enum(name) | Type::Composite(name) => {
                self.names.insert(name.clone());
            }
            Type::Array(inner) => self.ty(inner),
            _ => {}
        }
    }

    fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Field { row, .. } if row == "auth" => self.auth = true,
            Expr::Column { model, .. } => {
                self.names.insert(model.clone());
            }
            Expr::Call {
                name,
                args,
                builtin,
            } => {
                if !builtin {
                    self.routines.insert(name.clone());
                }
                args.iter().for_each(|a| self.expr(a));
            }
            Expr::Not(inner) | Expr::Neg(inner) => self.expr(inner),
            Expr::Binary { left, right, .. } => {
                self.expr(left);
                self.expr(right);
            }
            Expr::Query {
                model,
                value,
                filter,
                ..
            } => {
                self.names.insert(model.clone());
                [value, filter]
                    .into_iter()
                    .flatten()
                    .for_each(|e| self.expr(e));
            }
            _ => {}
        }
    }
}

/// A model needs its field types, the models its relations, edge ends and traversals reach,
/// the roles its rules and denials name, what its rule conditions use, and the functions its
/// defaults call.
pub(crate) fn model(m: &Model) -> Needs {
    let mut needs = Needs::default();
    for field in &m.fields {
        match &field.kind {
            FieldKind::Scalar(s) => {
                needs.ty(&s.ty);
                if let Some(crate::ir::DefaultValue::Call(name)) = &s.default {
                    needs.routines.insert(name.clone());
                }
                for deny in &s.deny {
                    needs.names.extend(deny.roles.iter().cloned());
                }
            }
            FieldKind::Relation(r) => {
                needs.names.insert(r.model.clone());
            }
        }
    }
    if let Some(edge) = &m.edge {
        needs.names.insert(edge.from_model.clone());
        needs.names.insert(edge.to_model.clone());
    }
    for t in &m.traversals {
        needs.names.insert(t.model.clone());
        needs.names.insert(t.edge.clone());
    }
    for rule in &m.rules {
        needs.names.extend(rule.roles.iter().cloned());
        rule.using
            .iter()
            .chain(&rule.check)
            .for_each(|e| needs.expr(e));
    }
    // `model Name in source` brings the datasource it names.
    needs.names.extend(m.datasource.clone());
    needs.names.remove(&m.name);
    needs
}

/// A type needs the enums and types of its fields.
pub(crate) fn type_def(t: &TypeDef) -> Needs {
    let mut needs = Needs::default();
    t.fields
        .iter()
        .chain(&t.extra)
        .for_each(|f| needs.ty(&f.ty));
    needs.names.remove(&t.name);
    needs
}

/// A role needs the roles it inherits.
pub(crate) fn role(r: &Role) -> Needs {
    Needs {
        names: r.parents.iter().cloned().collect(),
        ..Needs::default()
    }
}
