use crate::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Instruction {
    Let {
        name: String,
        value: Expr,
    },
    If {
        condition: Expr,
        then_body: Vec<Instruction>,
        else_body: Vec<Instruction>,
    },
    TryCatch {
        body: Vec<Instruction>,
        handler: Vec<Instruction>,
    },
    ForEach {
        table: String,
        binding: String,
        body: Vec<Instruction>,
    },
    Insert {
        table: String,
        fields: BTreeMap<String, Expr>,
    },
    Put {
        table: String,
        fields: BTreeMap<String, Expr>,
    },
    Delete {
        table: String,
        key: Vec<Expr>,
    },
    SetNew {
        field: String,
        value: Expr,
    },
    Call {
        routine: String,
        args: Vec<Expr>,
    },
    Return(Expr),
    Raise,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Routine {
    pub name: String,
    pub params: Vec<String>,
    #[serde(default)]
    pub param_types: Vec<DataType>,
    #[serde(default)]
    pub return_type: Option<DataType>,
    pub read_only: bool,
    pub body: Vec<Instruction>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TriggerEvent {
    Insert,
    Update,
    Delete,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TriggerTiming {
    Before,
    After,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Trigger {
    pub name: String,
    pub table: String,
    pub event: TriggerEvent,
    pub timing: TriggerTiming,
    pub order: i32,
    pub routine: String,
}

impl Transaction {
    pub fn call(&mut self, name: &str, args: &[Datum]) -> Result<Datum> {
        self.statement(|tx| {
            let routine = tx.routine(name)?;
            if routine.params.len() != args.len() || routine.param_types.len() != args.len() {
                return Err(Error::Validation("routine arity or signature".into()));
            }
            for (t, v) in routine.param_types.iter().zip(args) {
                if v.value() != &Value::Null
                    && let Err(e) = validate_value(t, v.value())
                {
                    tx.observe_control(v.provenance());
                    return Err(e);
                }
            }
            let mut env = LabeledRow::default();
            for (n, a) in routine.params.iter().zip(args) {
                env.fields.insert(n.clone(), a.clone());
            }
            let mut new = LabeledRow::default();
            tx.run_routine(&routine, &mut env, &mut new)
        })
    }
    pub(crate) fn run_routine(
        &mut self,
        routine: &Routine,
        env: &mut LabeledRow,
        new: &mut LabeledRow,
    ) -> Result<Datum> {
        self.authorize_routine(&routine.name)?;
        if self.call_depth >= self.limits().routine_frames {
            return Err(Error::ResourceLimit("routine call depth".into()));
        }
        self.call_depth += 1;
        let result = self.run_instructions(&routine.body, routine.read_only, env, new);
        self.call_depth -= 1;
        let result = result?.unwrap_or_else(|| Datum::derived(Value::Null, [self.control]));
        if let Some(t) = &routine.return_type
            && result.value() != &Value::Null
            && let Err(e) = validate_value(t, result.value())
        {
            self.observe_control(result.provenance());
            return Err(e);
        }
        Ok(result)
    }
    fn run_instructions(
        &mut self,
        ops: &[Instruction],
        read_only: bool,
        env: &mut LabeledRow,
        new: &mut LabeledRow,
    ) -> Result<Option<Datum>> {
        for op in ops {
            self.charge(1)?;
            self.routine_steps += 1;
            if self.routine_steps > self.limits().routine_steps {
                return Err(Error::ResourceLimit("routine steps".into()));
            }
            let mut context = env.clone();
            for (k, v) in &new.fields {
                context.fields.insert(format!("NEW.{k}"), v.clone());
            }
            match op {
                Instruction::Let { name, value } => {
                    let v = self
                        .evaluate(value, &context, &[])?
                        .with_provenance(self.control);
                    env.fields.insert(name.clone(), v);
                }
                Instruction::If {
                    condition,
                    then_body,
                    else_body,
                } => {
                    let v = self.evaluate(condition, &context, &[])?;
                    self.observe_control(v.provenance());
                    let body = if v.value().as_bool()? {
                        then_body
                    } else {
                        else_body
                    };
                    if let Some(v) = self.run_instructions(body, read_only, env, new)? {
                        return Ok(Some(v.with_provenance(self.control)));
                    }
                }
                Instruction::TryCatch { body, handler } => {
                    let savepoint = self.savepoint();
                    match self.run_instructions(body, read_only, env, new) {
                        Ok(Some(v)) => return Ok(Some(v)),
                        Ok(None) => {}
                        Err(_) => {
                            self.rollback_to(savepoint)?;
                            if let Some(v) = self.run_instructions(handler, read_only, env, new)? {
                                return Ok(Some(v.with_provenance(self.control)));
                            }
                        }
                    }
                }
                Instruction::ForEach {
                    table,
                    binding,
                    body,
                } => {
                    let relation = self.scan(table)?;
                    self.observe_control(relation.provenance);
                    for row in relation.rows {
                        for (k, v) in row.fields {
                            env.fields.insert(
                                format!("{binding}.{k}"),
                                v.with_provenance(row.provenance),
                            );
                        }
                        if let Some(v) = self.run_instructions(body, read_only, env, new)? {
                            return Ok(Some(v.with_provenance(self.control)));
                        }
                    }
                }
                Instruction::Insert { table, fields } | Instruction::Put { table, fields } => {
                    if read_only {
                        return Err(Error::Denied);
                    }
                    let mut row = LabeledRow {
                        fields: BTreeMap::new(),
                        provenance: self.control,
                    };
                    for (k, e) in fields {
                        row.fields
                            .insert(k.clone(), self.evaluate(e, &context, &[])?);
                    }
                    if matches!(op, Instruction::Insert { .. }) {
                        self.insert_labeled(table, row)?;
                    } else {
                        self.put_labeled(table, row)?;
                    }
                }
                Instruction::Delete { table, key } => {
                    if read_only {
                        return Err(Error::Denied);
                    }
                    let values = key
                        .iter()
                        .map(|e| self.evaluate(e, &context, &[]))
                        .collect::<Result<Vec<_>>>()?;
                    let p = values
                        .iter()
                        .fold(self.control, |p, v| p.union(v.provenance()));
                    let key = values.iter().map(|v| v.value().clone()).collect();
                    self.delete_labeled(table, &key, p)?;
                }
                Instruction::SetNew { field, value } => {
                    if read_only {
                        return Err(Error::Denied);
                    }
                    let v = self
                        .evaluate(value, &context, &[])?
                        .with_provenance(self.control);
                    new.fields.insert(field.clone(), v);
                    new.provenance = new.provenance.union(self.control);
                }
                Instruction::Call { routine, args } => {
                    let routine = self.routine(routine)?;
                    if read_only && !routine.read_only {
                        return Err(Error::Denied);
                    }
                    let args = args
                        .iter()
                        .map(|e| self.evaluate(e, &context, &[]))
                        .collect::<Result<Vec<_>>>()?;
                    if routine.params.len() != args.len() || routine.param_types.len() != args.len()
                    {
                        return Err(Error::Validation("routine arity".into()));
                    }
                    let mut child = LabeledRow::default();
                    for ((n, t), a) in routine.params.iter().zip(&routine.param_types).zip(args) {
                        if a.value() != &Value::Null
                            && let Err(e) = validate_value(t, a.value())
                        {
                            self.observe_control(a.provenance());
                            return Err(e);
                        }
                        child.fields.insert(n.clone(), a);
                    }
                    let result = self.run_routine(&routine, &mut child, new)?;
                    self.observe_control(result.provenance());
                }
                Instruction::Return(expr) => {
                    return Ok(Some(
                        self.evaluate(expr, &context, &[])?
                            .with_provenance(self.control),
                    ));
                }
                Instruction::Raise => {
                    return Err(Error::Validation("routine rejected statement".into()));
                }
            }
        }
        Ok(None)
    }
}
