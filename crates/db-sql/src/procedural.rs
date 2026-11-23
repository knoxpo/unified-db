//! The deliberately small CORE_SQL compiler. Token boundaries come from sqlparser;
//! scalar expressions and ordinary DML are parsed by its SQL parser as well.
use std::collections::{BTreeMap, BTreeSet};

use db_core::{
    Column, DataType, EdgeType, Error, Expr, Instruction, Result, Routine, SearchIndex,
    StoragePolicy, Table, Transaction, Trigger, TriggerEvent, TriggerTiming, Value,
};
use sqlparser::{
    ast::{self, SetExpr, Statement},
    dialect::GenericDialect,
    tokenizer::{Token, Tokenizer},
};

use crate::{
    LabeledResult,
    bind::{Binder, Scope, ident, object_name, table_name},
    ddl, unsupported,
};

struct Tokens {
    tokens: Vec<Token>,
    position: usize,
}

impl Tokens {
    fn new(sql: &str) -> Result<Self> {
        if sql.len() > 16 * 1024 * 1024 {
            return Err(Error::ResourceLimit("SQL request bytes".into()));
        }
        let tokens = Tokenizer::new(&GenericDialect {}, sql)
            .tokenize()
            .map_err(|_| Error::Validation("invalid SQL syntax".into()))?
            .into_iter()
            .filter(|token| !matches!(token, Token::Whitespace(_)))
            .collect();
        Ok(Self {
            tokens,
            position: 0,
        })
    }
    fn word(&self, word: &str) -> bool {
        matches!(self.tokens.get(self.position), Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(word))
    }
    fn eat(&mut self, word: &str) -> bool {
        if self.word(word) {
            self.position += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, word: &str) -> Result<()> {
        if self.eat(word) {
            Ok(())
        } else {
            Err(Error::Validation(format!("expected {word}")))
        }
    }
    fn token(&mut self, expected: Token) -> Result<()> {
        if self.tokens.get(self.position) == Some(&expected) {
            self.position += 1;
            Ok(())
        } else {
            Err(Error::Validation("unexpected SQL token".into()))
        }
    }
    fn name(&mut self) -> Result<String> {
        let Some(Token::Word(word)) = self.tokens.get(self.position) else {
            return Err(Error::Validation("expected identifier".into()));
        };
        let name = if word.quote_style.is_some() {
            word.value.clone()
        } else {
            word.value.to_lowercase()
        };
        self.position += 1;
        Ok(name)
    }
    fn local_name(&mut self) -> Result<String> {
        let name = self.name()?;
        if name.is_empty() || name.contains('.') {
            return Err(unsupported(
                "qualified column, parameter, or variable identifiers",
            ));
        }
        Ok(name)
    }
    fn resource_name(&mut self, tx: &Transaction) -> Result<String> {
        let mut name = self.local_name()?;
        if self.tokens.get(self.position) == Some(&Token::Period) {
            self.position += 1;
            name.push('.');
            name.push_str(&self.local_name()?);
        }
        if self.tokens.get(self.position) == Some(&Token::Period) {
            return Err(unsupported("database-qualified collection identifiers"));
        }
        tx.resolve_sql_name(&name)
    }
    fn text(&mut self) -> Result<String> {
        let text = match self.tokens.get(self.position) {
            Some(Token::SingleQuotedString(text)) => text.clone(),
            Some(Token::DollarQuotedString(text)) => text.value.clone(),
            _ => {
                return Err(Error::Validation(
                    "expected quoted SQL body or JSON schema".into(),
                ));
            }
        };
        self.position += 1;
        Ok(text)
    }
    fn unsigned(&mut self) -> Result<u64> {
        let Some(Token::Number(number, _)) = self.tokens.get(self.position) else {
            return Err(Error::Validation("expected nonnegative integer".into()));
        };
        let number = number
            .parse()
            .map_err(|_| Error::Validation("invalid integer".into()))?;
        self.position += 1;
        Ok(number)
    }
    fn finish(&mut self) -> Result<()> {
        if self.tokens.get(self.position) == Some(&Token::SemiColon) {
            self.position += 1;
        }
        if self.position == self.tokens.len() {
            Ok(())
        } else {
            Err(unsupported("unexpected trailing SQL syntax"))
        }
    }
    fn until(&mut self, words: &[&str], semicolon: bool) -> Result<Vec<Token>> {
        let start = self.position;
        let mut depth = 0usize;
        while let Some(token) = self.tokens.get(self.position) {
            if depth == 0
                && (words.iter().any(|word| self.word(word))
                    || (semicolon && token == &Token::SemiColon))
            {
                return Ok(self.tokens[start..self.position].to_vec());
            }
            match token {
                Token::LParen => {
                    depth += 1;
                    if depth > 64 {
                        return Err(Error::ResourceLimit("SQL nesting".into()));
                    }
                }
                Token::RParen => {
                    depth = depth
                        .checked_sub(1)
                        .ok_or_else(|| Error::Validation("unbalanced parentheses".into()))?;
                }
                _ => {}
            }
            self.position += 1;
        }
        Err(Error::Validation(
            "unterminated procedural statement".into(),
        ))
    }
    fn parentheses(&mut self) -> Result<Vec<Token>> {
        self.token(Token::LParen)?;
        let start = self.position;
        let mut depth = 1usize;
        while let Some(token) = self.tokens.get(self.position) {
            match token {
                Token::LParen => {
                    depth += 1;
                    if depth > 64 {
                        return Err(Error::ResourceLimit("SQL nesting".into()));
                    }
                }
                Token::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        let tokens = self.tokens[start..self.position].to_vec();
                        self.position += 1;
                        return Ok(tokens);
                    }
                }
                _ => {}
            }
            self.position += 1;
        }
        Err(Error::Validation("unterminated parentheses".into()))
    }
}

fn sql(tokens: &[Token]) -> String {
    tokens
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

fn comma_groups(tokens: &[Token]) -> Result<Vec<Vec<Token>>> {
    let mut depth = 0usize;
    let mut groups = vec![Vec::new()];
    for token in tokens {
        match token {
            Token::LParen => depth += 1,
            Token::RParen => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| Error::Validation("unbalanced parentheses".into()))?
            }
            Token::Comma if depth == 0 => {
                groups.push(Vec::new());
                continue;
            }
            _ => {}
        }
        groups
            .last_mut()
            .expect("initial group")
            .push(token.clone());
    }
    if depth != 0 {
        return Err(Error::Validation("unbalanced parentheses".into()));
    }
    Ok(groups)
}

fn parse_type(tokens: &[Token], tx: &Transaction) -> Result<DataType> {
    let Statement::CreateTable(table) =
        crate::parse(&format!("CREATE TABLE __type (value {})", sql(tokens)))?
    else {
        return Err(Error::Validation("expected data type".into()));
    };
    let [column] = table.columns.as_slice() else {
        return Err(Error::Validation("expected data type".into()));
    };
    if !column.options.is_empty() || !table.constraints.is_empty() {
        return Err(unsupported("routine parameter defaults or modifiers"));
    }
    ddl::column_type(&column.data_type, tx)
}

pub(crate) fn try_execute(tx: &mut Transaction, input: &str) -> Result<Option<LabeledResult>> {
    let mut tokens = Tokens::new(input)?;
    if !tokens.eat("CREATE") {
        return Ok(None);
    }
    if tokens.eat("FUNCTION") {
        create_routine(tx, &mut tokens, true, input)?;
    } else if tokens.eat("PROCEDURE") {
        create_routine(tx, &mut tokens, false, input)?;
    } else if tokens.eat("TRIGGER") {
        create_trigger(tx, &mut tokens)?;
    } else if tokens.eat("TYPE") {
        let name = tokens.name()?;
        tokens.expect("AS")?;
        tokens.expect("ENUM")?;
        let labels = tokens.parentheses()?;
        let mut values = Vec::new();
        for label in comma_groups(&labels)? {
            let mut label = Tokens {
                tokens: label,
                position: 0,
            };
            values.push(label.text()?);
            label.finish()?;
        }
        tokens.finish()?;
        tx.register_type(&name, DataType::Enum(values))?;
    } else if tokens.eat("DOMAIN") {
        let name = tokens.name()?;
        tokens.expect("AS")?;
        let start = tokens.position;
        let mut nesting = 0usize;
        while tokens.position < tokens.tokens.len() {
            let token = &tokens.tokens[tokens.position];
            if nesting == 0 && (tokens.word("CHECK") || token == &Token::SemiColon) {
                break;
            }
            match token {
                Token::LParen => nesting += 1,
                Token::RParen => nesting = nesting.saturating_sub(1),
                _ => {}
            }
            tokens.position += 1;
        }
        let base = parse_type(&tokens.tokens[start..tokens.position], tx)?;
        let check = if tokens.eat("CHECK") {
            let expression = tokens.parentheses()?;
            Some(Box::new(crate::compile_expression(
                &sql(&expression),
                &["value".into()],
                0,
            )?))
        } else {
            None
        };
        tokens.finish()?;
        tx.register_type(
            &name,
            DataType::Domain {
                name: name.clone(),
                base: Box::new(base),
                check,
                round: None,
            },
        )?;
    } else if tokens.eat("JSON") {
        tokens.expect("SCHEMA")?;
        let name = tokens.name()?;
        tokens.expect("VERSION")?;
        let version = tokens.unsigned()?;
        tokens.expect("AS")?;
        let schema = db_core::parse_json(&tokens.text()?)?;
        tokens.finish()?;
        tx.register_json_schema(&name, version, schema)?;
    } else if tokens.eat("FULLTEXT") {
        create_fulltext(tx, &mut tokens)?;
    } else if tokens.eat("EDGE") {
        create_edge(tx, &mut tokens)?;
    } else if tokens.eat("TABLE") {
        return typed_table(tx, &tokens.tokens);
    } else {
        return Ok(None);
    }
    Ok(Some(LabeledResult::affected(0)))
}

fn create_routine(
    tx: &mut Transaction,
    tokens: &mut Tokens,
    function: bool,
    source: &str,
) -> Result<()> {
    let name = tokens.name()?;
    let arguments = tokens.parentheses()?;
    let mut params = Vec::new();
    let mut types = Vec::new();
    if !arguments.is_empty() {
        for group in comma_groups(&arguments)? {
            let mut group = Tokens {
                tokens: group,
                position: 0,
            };
            group.eat("IN");
            let name = group.local_name()?;
            if params.contains(&name) {
                return Err(Error::Validation("duplicate parameter".into()));
            }
            params.push(name);
            types.push(parse_type(&group.tokens[group.position..], tx)?);
        }
    }
    let mut trigger = false;
    let return_type = if function {
        tokens.expect("RETURNS")?;
        let kind = tokens.until(&["LANGUAGE"], false)?;
        if sql(&kind).eq_ignore_ascii_case("TRIGGER") {
            trigger = true;
            None
        } else {
            Some(parse_type(&kind, tx)?)
        }
    } else {
        None
    };
    tokens.expect("LANGUAGE")?;
    // Preserve saved routine sources from before the database core rename.
    if !tokens.eat("KERNEL_SQL") {
        tokens.expect("CORE_SQL")?;
    }
    tokens.expect("AS")?;
    let body = tokens.text()?;
    tokens.finish()?;
    let mut compiler = Compiler {
        tx,
        variables: params.iter().cloned().collect(),
        trigger,
        tokens: Tokens::new(&body)?,
    };
    if trigger {
        for window in compiler.tokens.tokens.windows(3) {
            if let [Token::Word(prefix), Token::Period, Token::Word(field)] = window
                && matches!(prefix.value.to_ascii_uppercase().as_str(), "NEW" | "OLD")
            {
                let field = if field.quote_style.is_some() {
                    field.value.clone()
                } else {
                    field.value.to_lowercase()
                };
                compiler
                    .variables
                    .insert(format!("{}.{field}", prefix.value.to_ascii_uppercase()));
            }
        }
    }
    compiler.tokens.expect("BEGIN")?;
    let body = compiler.block(0)?;
    compiler.tokens.expect("END")?;
    compiler.tokens.finish()?;
    tx.register_routine(Routine {
        name: name.clone(),
        params,
        param_types: types,
        return_type,
        read_only: function && !trigger,
        body,
    })?;
    tx.set_routine_source(&name, source.into())
}

struct Compiler<'a> {
    tx: &'a Transaction,
    variables: BTreeSet<String>,
    trigger: bool,
    tokens: Tokens,
}

impl Compiler<'_> {
    fn expression(&self, tokens: &[Token], extra: Option<&Scope>) -> Result<Expr> {
        let expression = crate::bind::parse_scalar(&sql(tokens))?;
        let mut scope = Scope::raw(self.variables.iter().cloned());
        if let Some(extra) = extra {
            scope = scope.merge(extra)?;
        }
        let mut binder = Binder::new(&scope, None, &[]);
        binder.raw_columns = true;
        binder.bind(&expression)
    }
    fn block(&mut self, depth: usize) -> Result<Vec<Instruction>> {
        if depth >= 32 {
            return Err(Error::ResourceLimit("procedural nesting".into()));
        }
        let mut body = Vec::new();
        while self.tokens.position < self.tokens.tokens.len()
            && !self.tokens.word("END")
            && !self.tokens.word("ELSE")
        {
            if body.len() >= 10_000 {
                return Err(Error::ResourceLimit("routine instructions".into()));
            }
            if self.tokens.eat("IF") {
                let condition = self.tokens.until(&["THEN"], false)?;
                let condition = self.expression(&condition, None)?;
                self.tokens.expect("THEN")?;
                let variables = self.variables.clone();
                let then_body = self.block(depth + 1)?;
                self.variables = variables.clone();
                let else_body = if self.tokens.eat("ELSE") {
                    self.block(depth + 1)?
                } else {
                    Vec::new()
                };
                self.variables = variables;
                self.tokens.expect("END")?;
                self.tokens.expect("IF")?;
                self.tokens.token(Token::SemiColon)?;
                body.push(Instruction::If {
                    condition,
                    then_body,
                    else_body,
                });
            } else if self.tokens.eat("FOR") {
                let binding = self.tokens.local_name()?;
                self.tokens.expect("IN")?;
                let table = self.tokens.resource_name(self.tx)?;
                self.tokens.expect("LOOP")?;
                let descriptor = self.tx.table(&table)?;
                let variables = self.variables.clone();
                for column in descriptor.columns {
                    self.variables.insert(format!("{binding}.{}", column.name));
                }
                let child = self.block(depth + 1)?;
                self.variables = variables;
                self.tokens.expect("END")?;
                self.tokens.expect("LOOP")?;
                self.tokens.token(Token::SemiColon)?;
                body.push(Instruction::ForEach {
                    table,
                    binding,
                    body: child,
                });
            } else if self.tokens.eat("RETURN") {
                let expression = self.tokens.until(&[], true)?;
                let expression = if self.trigger && sql(&expression).eq_ignore_ascii_case("NEW") {
                    Expr::Literal(Value::Null)
                } else {
                    self.expression(&expression, None)?
                };
                self.tokens.token(Token::SemiColon)?;
                body.push(Instruction::Return(expression));
            } else if self.tokens.eat("RAISE") {
                self.tokens.until(&[], true)?;
                self.tokens.token(Token::SemiColon)?;
                body.push(Instruction::Raise);
            } else if self.tokens.word("LET") || self.tokens.word("SET") {
                let declare = self.tokens.eat("LET");
                if !declare {
                    self.tokens.expect("SET")?;
                }
                let mut name = self.tokens.local_name()?;
                let is_new = name.eq_ignore_ascii_case("NEW")
                    && self.tokens.tokens.get(self.tokens.position) == Some(&Token::Period);
                if is_new {
                    self.tokens.token(Token::Period)?;
                    name = self.tokens.local_name()?;
                    if !self.trigger || declare {
                        return Err(unsupported(
                            "SET NEW is permitted only in trigger functions",
                        ));
                    }
                }
                self.tokens.token(Token::Eq)?;
                let expression = self.tokens.until(&[], true)?;
                let value = self.expression(&expression, None)?;
                self.tokens.token(Token::SemiColon)?;
                if is_new {
                    body.push(Instruction::SetNew { field: name, value });
                } else {
                    if declare == self.variables.contains(&name) {
                        return Err(Error::Validation(
                            "LET declares a new variable; SET requires an existing variable".into(),
                        ));
                    }
                    self.variables.insert(name.clone());
                    body.push(Instruction::Let { name, value });
                }
            } else {
                let statement = self.tokens.until(&[], true)?;
                self.tokens.token(Token::SemiColon)?;
                body.extend(self.statement(crate::parse(&sql(&statement))?)?);
            }
        }
        Ok(body)
    }
    fn statement(&self, statement: Statement) -> Result<Vec<Instruction>> {
        match statement {
            Statement::Insert(insert) => {
                if insert.on.is_some()
                    || insert.returning.is_some()
                    || insert.or.is_some()
                    || insert.ignore
                    || insert.overwrite
                    || insert.replace_into
                    || !insert.assignments.is_empty()
                    || insert.output.is_some()
                    || insert.partitioned.is_some()
                    || insert.settings.is_some()
                    || insert.table_alias.is_some()
                    || insert.format_clause.is_some()
                    || !insert.after_columns.is_empty()
                    || insert.priority.is_some()
                    || insert.insert_alias.is_some()
                    || insert.multi_table_insert_type.is_some()
                    || !insert.multi_table_into_clauses.is_empty()
                    || !insert.multi_table_when_clauses.is_empty()
                    || insert.multi_table_else_clause.is_some()
                    || !insert.optimizer_hints.is_empty()
                {
                    return Err(unsupported("procedural INSERT options"));
                }
                let ast::TableObject::TableName(table) = &insert.table else {
                    return Err(unsupported("procedural INSERT target"));
                };
                let table = table_name(self.tx, table)?;
                let descriptor = self.tx.table(&table)?;
                let names = if insert.columns.is_empty() {
                    descriptor
                        .columns
                        .iter()
                        .map(|c| c.name.clone())
                        .collect::<Vec<_>>()
                } else {
                    insert
                        .columns
                        .iter()
                        .map(object_name)
                        .collect::<Result<_>>()?
                };
                if names.iter().collect::<BTreeSet<_>>().len() != names.len()
                    || names
                        .iter()
                        .any(|name| !descriptor.columns.iter().any(|c| &c.name == name))
                {
                    return Err(Error::Validation("procedural INSERT columns".into()));
                }
                let source = insert
                    .source
                    .ok_or_else(|| unsupported("procedural INSERT source"))?;
                if source.with.is_some()
                    || source.order_by.is_some()
                    || source.limit_clause.is_some()
                {
                    return Err(unsupported("procedural INSERT source modifiers"));
                }
                let SetExpr::Values(values) = *source.body else {
                    return Err(unsupported("procedural INSERT supports VALUES only"));
                };
                let mut body = Vec::new();
                for row in values.rows {
                    if row.len() != names.len() {
                        return Err(Error::Validation("procedural INSERT arity".into()));
                    }
                    let mut fields = BTreeMap::new();
                    for (name, expression) in names.iter().zip(row.iter()) {
                        let expression = Tokens::new(&expression.to_string())?;
                        fields.insert(name.clone(), self.expression(&expression.tokens, None)?);
                    }
                    for column in &descriptor.columns {
                        fields
                            .entry(column.name.clone())
                            .or_insert(Expr::Literal(Value::Null));
                    }
                    body.push(Instruction::Insert {
                        table: table.clone(),
                        fields,
                    });
                }
                Ok(body)
            }
            Statement::Call(function) => {
                let scope = Scope::raw(self.variables.iter().cloned());
                let mut binder = Binder::new(&scope, None, &[]);
                binder.raw_columns = true;
                let Expr::Call { args, .. } =
                    binder.bind(&ast::Expr::Function(function.clone()))?
                else {
                    return Err(unsupported("procedural CALL"));
                };
                Ok(vec![Instruction::Call {
                    routine: object_name(&function.name)?,
                    args,
                }])
            }
            Statement::Update(update) => {
                if !update.table.joins.is_empty()
                    || update.from.is_some()
                    || update.returning.is_some()
                    || update.output.is_some()
                    || !update.order_by.is_empty()
                    || update.limit.is_some()
                    || update.or.is_some()
                    || !update.optimizer_hints.is_empty()
                {
                    return Err(unsupported("procedural UPDATE modifiers"));
                }
                let ast::TableFactor::Table {
                    name,
                    alias: None,
                    args: None,
                    with_hints,
                    version: None,
                    with_ordinality: false,
                    partitions,
                    json_path: None,
                    sample: None,
                    index_hints,
                } = update.table.relation
                else {
                    return Err(unsupported("procedural UPDATE target"));
                };
                if !with_hints.is_empty() || !partitions.is_empty() || !index_hints.is_empty() {
                    return Err(unsupported("procedural UPDATE target options"));
                }
                let table = table_name(self.tx, &name)?;
                let descriptor = self.tx.table(&table)?;
                let binding = "__update_row".to_string();
                let scope = Scope::table(&descriptor, &binding);
                let mut fields = descriptor
                    .columns
                    .iter()
                    .map(|c| {
                        (
                            c.name.clone(),
                            Expr::Column(format!("{binding}.{}", c.name)),
                        )
                    })
                    .collect::<BTreeMap<_, _>>();
                for assignment in update.assignments {
                    let ast::AssignmentTarget::ColumnName(column) = assignment.target else {
                        return Err(unsupported("procedural UPDATE tuple"));
                    };
                    let column = object_name(&column)?;
                    if !fields.contains_key(&column) || descriptor.primary_key.contains(&column) {
                        return Err(unsupported("unknown column or primary-key update"));
                    }
                    fields.insert(
                        column,
                        self.expression(
                            &Tokens::new(&assignment.value.to_string())?.tokens,
                            Some(&scope),
                        )?,
                    );
                }
                let condition = update
                    .selection
                    .map(|expression| {
                        self.expression(&Tokens::new(&expression.to_string())?.tokens, Some(&scope))
                    })
                    .transpose()?
                    .unwrap_or(Expr::Literal(Value::Bool(true)));
                Ok(vec![Instruction::ForEach {
                    table: table.clone(),
                    binding,
                    body: vec![Instruction::If {
                        condition,
                        then_body: vec![Instruction::Put { table, fields }],
                        else_body: vec![],
                    }],
                }])
            }
            Statement::Delete(delete) => {
                if !delete.tables.is_empty()
                    || delete.using.is_some()
                    || delete.returning.is_some()
                    || delete.output.is_some()
                    || !delete.order_by.is_empty()
                    || delete.limit.is_some()
                    || !delete.optimizer_hints.is_empty()
                {
                    return Err(unsupported("procedural DELETE modifiers"));
                }
                let (ast::FromTable::WithFromKeyword(from) | ast::FromTable::WithoutKeyword(from)) =
                    delete.from;
                let [from] = from.as_slice() else {
                    return Err(unsupported("procedural DELETE requires one table"));
                };
                if !from.joins.is_empty() {
                    return Err(unsupported("procedural DELETE joins"));
                }
                let ast::TableFactor::Table {
                    name,
                    alias: None,
                    args: None,
                    with_hints,
                    version: None,
                    with_ordinality: false,
                    partitions,
                    json_path: None,
                    sample: None,
                    index_hints,
                } = &from.relation
                else {
                    return Err(unsupported("procedural DELETE target"));
                };
                if !with_hints.is_empty() || !partitions.is_empty() || !index_hints.is_empty() {
                    return Err(unsupported("procedural DELETE target options"));
                }
                let table = table_name(self.tx, name)?;
                let descriptor = self.tx.table(&table)?;
                let binding = "__delete_row".to_string();
                let scope = Scope::table(&descriptor, &binding);
                let condition = delete
                    .selection
                    .map(|expression| {
                        self.expression(&Tokens::new(&expression.to_string())?.tokens, Some(&scope))
                    })
                    .transpose()?
                    .unwrap_or(Expr::Literal(Value::Bool(true)));
                let key = descriptor
                    .primary_key
                    .iter()
                    .map(|column| Expr::Column(format!("{binding}.{column}")))
                    .collect();
                Ok(vec![Instruction::ForEach {
                    table: table.clone(),
                    binding,
                    body: vec![Instruction::If {
                        condition,
                        then_body: vec![Instruction::Delete { table, key }],
                        else_body: vec![],
                    }],
                }])
            }
            _ => Err(unsupported(
                "procedural statement; use LET, SET, IF, FOR, INSERT, UPDATE, DELETE, CALL, RETURN, or RAISE",
            )),
        }
    }
}

fn create_trigger(tx: &mut Transaction, tokens: &mut Tokens) -> Result<()> {
    let name = tokens.name()?;
    let timing = if tokens.eat("BEFORE") {
        TriggerTiming::Before
    } else {
        tokens.expect("AFTER")?;
        TriggerTiming::After
    };
    let mut events = Vec::new();
    loop {
        let event = if tokens.eat("INSERT") {
            TriggerEvent::Insert
        } else if tokens.eat("UPDATE") {
            TriggerEvent::Update
        } else {
            tokens.expect("DELETE")?;
            TriggerEvent::Delete
        };
        if events.contains(&event) {
            return Err(Error::Validation("duplicate trigger event".into()));
        }
        events.push(event);
        if !tokens.eat("OR") {
            break;
        }
    }
    tokens.expect("ON")?;
    let table = tokens.resource_name(tx)?;
    tokens.expect("FOR")?;
    tokens.expect("EACH")?;
    tokens.expect("ROW")?;
    tokens.expect("ORDER")?;
    let negative = if tokens.tokens.get(tokens.position) == Some(&Token::Minus) {
        tokens.position += 1;
        true
    } else {
        false
    };
    let order = i32::try_from(tokens.unsigned()?)
        .map_err(|_| Error::Validation("trigger order out of range".into()))?;
    let order = if negative { -order } else { order };
    tokens.expect("EXECUTE")?;
    tokens.expect("FUNCTION")?;
    let routine = tokens.name()?;
    if !tokens.parentheses()?.is_empty() {
        return Err(unsupported("trigger function arguments"));
    }
    tokens.finish()?;
    let multiple = events.len() > 1;
    for event in events {
        let name = if multiple {
            format!("{name}:{event:?}")
        } else {
            name.clone()
        };
        tx.register_trigger(Trigger {
            name,
            table: table.clone(),
            event,
            timing,
            order,
            routine: routine.clone(),
        })?;
    }
    Ok(())
}

fn create_fulltext(tx: &mut Transaction, tokens: &mut Tokens) -> Result<()> {
    tokens.expect("INDEX")?;
    let name = tokens.name()?;
    tokens.expect("ON")?;
    let table = tokens.resource_name(tx)?;
    let fields = tokens.parentheses()?;
    let mut weights = BTreeMap::new();
    for group in comma_groups(&fields)? {
        let mut field = Tokens {
            tokens: group,
            position: 0,
        };
        let name = field.local_name()?;
        let weight = if field.eat("WEIGHT") {
            let Some(Token::Number(weight, _)) = field.tokens.get(field.position) else {
                return Err(Error::Validation("field weight".into()));
            };
            let weight = weight
                .parse::<f64>()
                .map_err(|_| Error::Validation("field weight".into()))?;
            field.position += 1;
            weight
        } else {
            1.0
        };
        field.finish()?;
        if weights.insert(name, weight).is_some() {
            return Err(Error::Validation("duplicate search field".into()));
        }
    }
    let mut analyzer = None;
    if tokens.eat("WITH") {
        let options = tokens.parentheses()?;
        let mut seen = BTreeSet::new();
        for option in comma_groups(&options)? {
            let mut option = Tokens {
                tokens: option,
                position: 0,
            };
            let name = option.name()?;
            if !seen.insert(name.clone()) {
                return Err(Error::Validation("duplicate fulltext option".into()));
            }
            option.token(Token::Eq)?;
            match name.as_str() {
                "analyzer" => {
                    let named = option.text()?;
                    if !db_core::search_analyzers().contains(&named.as_str()) {
                        return Err(unsupported(
                            "search analyzer; use unicode_v1, folded_v1 or <language>_v1",
                        ));
                    }
                    analyzer = Some(named);
                }
                "security_scope" => {
                    if option.name()? != "tenant_id"
                        || !tx
                            .table(&table)?
                            .columns
                            .iter()
                            .any(|c| c.name == "tenant_id")
                    {
                        return Err(unsupported("explicit search scope must be tenant_id"));
                    }
                }
                _ => return Err(unsupported("fulltext option")),
            }
            option.finish()?;
        }
    }
    tokens.finish()?;
    let mut index = SearchIndex::new(name, weights);
    if let Some(analyzer) = analyzer {
        index.analyzer = analyzer;
    }
    tx.create_search_index(&table, index)
}

fn create_edge(tx: &mut Transaction, tokens: &mut Tokens) -> Result<()> {
    tokens.expect("TYPE")?;
    let name = tokens.resource_name(tx)?;
    let columns = tokens.parentheses()?;
    tokens.expect("FROM")?;
    let from_table = tokens.resource_name(tx)?;
    let from_columns = identifier_list(&tokens.parentheses()?)?;
    tokens.expect("TO")?;
    let to_table = tokens.resource_name(tx)?;
    let to_columns = identifier_list(&tokens.parentheses()?)?;
    let on_delete = if tokens.eat("ON") {
        tokens.expect("DELETE")?;
        if tokens.eat("CASCADE") {
            db_core::ReferentialAction::Cascade
        } else {
            tokens.expect("RESTRICT")?;
            db_core::ReferentialAction::Restrict
        }
    } else {
        db_core::ReferentialAction::Restrict
    };
    let storage = if tokens.eat("WITH") {
        let mut policy = Tokens {
            tokens: tokens.parentheses()?,
            position: 0,
        };
        policy.expect("STORAGE")?;
        policy.token(Token::Eq)?;
        let value = if policy.eat("DURABLE") {
            StoragePolicy::Durable
        } else {
            policy.expect("MEMORY_ONLY")?;
            StoragePolicy::MemoryOnly
        };
        policy.finish()?;
        value
    } else {
        StoragePolicy::Durable
    };
    tokens.finish()?;
    let Statement::CreateTable(create) = crate::parse(&format!(
        "CREATE TABLE \"{}\" ({})",
        name.replace('"', "\"\""),
        sql(&columns)
    ))?
    else {
        unreachable!()
    };
    let mut fields = Vec::new();
    let mut primary_key = Vec::new();
    for column in create.columns {
        let name = ident(&column.name);
        let mut nullable = true;
        for option in column.options {
            match option.option {
                ast::ColumnOption::NotNull => nullable = false,
                ast::ColumnOption::PrimaryKey(pk) => {
                    ddl::validate_primary(&pk)?;
                    primary_key.push(name.clone());
                    nullable = false;
                }
                _ => return Err(unsupported("edge column option; use PRIMARY KEY/NOT NULL")),
            }
        }
        fields.push(Column {
            name,
            data_type: ddl::column_type(&column.data_type, tx)?,
            nullable,
        });
    }
    for constraint in create.constraints {
        let ast::TableConstraint::PrimaryKey(pk) = constraint else {
            return Err(unsupported("edge table constraint"));
        };
        ddl::validate_primary(&pk)?;
        if !primary_key.is_empty() {
            return Err(Error::Validation("multiple edge primary keys".into()));
        }
        primary_key = ddl::index_columns(&pk.columns)?;
    }
    let mut table = Table::new(name, fields, primary_key, storage);
    table.edge = Some(EdgeType {
        on_delete,
        from_table,
        to_table,
        from_columns,
        to_columns,
    });
    tx.create_table(table)
}

fn identifier_list(tokens: &[Token]) -> Result<Vec<String>> {
    comma_groups(tokens)?
        .into_iter()
        .map(|tokens| {
            let mut tokens = Tokens {
                tokens,
                position: 0,
            };
            let name = tokens.local_name()?;
            tokens.finish()?;
            Ok(name)
        })
        .collect()
}

fn typed_table(tx: &mut Transaction, input: &[Token]) -> Result<Option<LabeledResult>> {
    let mut schemas = BTreeMap::new();
    let mut rewritten = Vec::new();
    let mut position = 0;
    let mut depth = 0usize;
    let mut column = None;
    while position < input.len() {
        let token = &input[position];
        match token {
            Token::LParen => {
                depth += 1;
                if depth == 1 {
                    column = None;
                }
            }
            Token::RParen => depth = depth.saturating_sub(1),
            Token::Comma if depth == 1 => column = None,
            Token::Word(word) if depth == 1 && column.is_none() => {
                column = Some(if word.quote_style.is_some() {
                    word.value.clone()
                } else {
                    word.value.to_lowercase()
                });
            }
            _ => {}
        }
        if depth == 1
            && matches!(token, Token::Word(word) if word.value.eq_ignore_ascii_case("JSON"))
            && input.get(position + 1) == Some(&Token::Lt)
        {
            let mut reference = Tokens {
                tokens: input[position + 2..].to_vec(),
                position: 0,
            };
            let name = reference.name()?;
            let (name, version) = if let Some((name, version)) = name.rsplit_once('@') {
                (
                    name.to_string(),
                    version
                        .parse::<u64>()
                        .map_err(|_| Error::Validation("JSON schema version".into()))?,
                )
            } else {
                let version = match reference.tokens.get(reference.position) {
                    Some(Token::Word(word)) if word.value.starts_with('@') => {
                        let version = word.value[1..]
                            .parse()
                            .map_err(|_| Error::Validation("JSON schema version".into()))?;
                        reference.position += 1;
                        version
                    }
                    _ => {
                        reference.token(Token::AtSign)?;
                        reference.unsigned()?
                    }
                };
                (name, version)
            };
            reference.token(Token::Gt)?;
            let schema = tx.json_schema(&name, version)?;
            let column = column
                .clone()
                .ok_or_else(|| Error::Validation("JSON schema column".into()))?;
            schemas.insert(column, schema);
            rewritten.push(token.clone());
            position += 2 + reference.position;
        } else {
            rewritten.push(token.clone());
            position += 1;
        }
    }
    if schemas.is_empty() {
        return Ok(None);
    }
    let Statement::CreateTable(create) = crate::parse(&sql(&rewritten))? else {
        return Err(unsupported("typed JSON table"));
    };
    ddl::create_table_with_schemas(tx, &create, &schemas)?;
    Ok(Some(LabeledResult::affected(0)))
}

#[cfg(test)]
mod namespace_tests {
    use super::*;
    use db_core::{Database, Row};
    fn fixture() -> (tempfile::TempDir, Database) {
        let directory = tempfile::tempdir().unwrap();
        let db = Database::open(directory.path(), [43; 32]).unwrap();
        let admin = db.admin_session("tenant");
        let mut tx = db.begin(&admin).unwrap();
        for namespace in ["analytics", "archive"] {
            tx.create_namespace(namespace).unwrap();
        }
        for name in ["rows", "analytics.rows", "archive.rows"] {
            tx.create_table(Table::new(
                name,
                vec![
                    Column {
                        name: "id".into(),
                        data_type: DataType::Int,
                        nullable: false,
                    },
                    Column {
                        name: "value".into(),
                        data_type: DataType::Text,
                        nullable: false,
                    },
                ],
                vec!["id".into()],
                StoragePolicy::Durable,
            ))
            .unwrap();
        }
        tx.insert(
            "rows",
            Row::from([
                ("id".into(), Value::Int(3)),
                ("value".into(), Value::Text("public".into())),
            ]),
        )
        .unwrap();
        tx.insert(
            "analytics.rows",
            Row::from([
                ("id".into(), Value::Int(1)),
                ("value".into(), Value::Text("analytics".into())),
            ]),
        )
        .unwrap();
        tx.insert(
            "archive.rows",
            Row::from([
                ("id".into(), Value::Int(2)),
                ("value".into(), Value::Text("archive".into())),
            ]),
        )
        .unwrap();
        tx.commit("fixture").unwrap();
        (directory, db)
    }
    #[test]
    fn compiled_procedural_resources_remain_bound_when_the_callers_namespace_changes() {
        let (_directory, db) = fixture();
        let admin = db.admin_session("tenant");
        let mut tx = db.begin(&admin).unwrap();
        tx.set_namespace("analytics").unwrap();
        let source = "CREATE PROCEDURE write_rows() LANGUAGE CORE_SQL AS $$ BEGIN FOR item IN rows LOOP LET observed = item.value; END LOOP; FOR item IN \"public\".\"rows\" LOOP LET observed = item.value; END LOOP; INSERT INTO rows VALUES (2, 'rows'); UPDATE archive.rows SET value = 'archive.rows' WHERE id = 2; DELETE FROM public.rows WHERE id = 3; END $$";
        assert!(try_execute(&mut tx, source).unwrap().is_some());
        let catalog = tx.admin_catalog().unwrap();
        let body = &catalog.routines[0].body;
        assert!(matches!(&body[0],Instruction::ForEach{table,..} if table=="analytics.rows"));
        assert!(matches!(&body[1],Instruction::ForEach{table,..} if table=="rows"));
        assert!(
            matches!(&body[2],Instruction::Insert{table,fields} if table=="analytics.rows" && fields["value"]==Expr::Literal(Value::Text("rows".into())))
        );
        let Instruction::ForEach { table, body, .. } = &body[3] else {
            panic!("UPDATE loop")
        };
        assert_eq!(table, "archive.rows");
        let Instruction::If { then_body, .. } = &body[0] else {
            panic!("UPDATE condition")
        };
        assert!(
            matches!(&then_body[0],Instruction::Put{table,fields} if table=="archive.rows" && fields["value"]==Expr::Literal(Value::Text("archive.rows".into())))
        );
        assert_eq!(catalog.routine_sources["write_rows"], source);
        tx.commit("procedure").unwrap();
        let mut tx = db.begin(&admin).unwrap();
        tx.set_namespace("archive").unwrap();
        tx.call("write_rows", &[]).unwrap();
        tx.commit("call").unwrap();
        let mut tx = db.begin(&admin).unwrap();
        assert!(tx.get("rows", &vec![Value::Int(3)]).unwrap().is_none());
        assert!(tx.get("rows", &vec![Value::Int(2)]).unwrap().is_none());
        assert_eq!(
            tx.get("analytics.rows", &vec![Value::Int(2)])
                .unwrap()
                .unwrap()
                .values()["value"],
            Value::Text("rows".into())
        );
        assert_eq!(
            tx.get("archive.rows", &vec![Value::Int(2)])
                .unwrap()
                .unwrap()
                .values()["value"],
            Value::Text("archive.rows".into())
        );
    }
    #[test]
    fn graph_search_and_trigger_definitions_use_canonical_tables_and_plain_local_names() {
        let (_directory, db) = fixture();
        let admin = db.admin_session("tenant");
        let mut tx = db.begin(&admin).unwrap();
        tx.set_namespace("analytics").unwrap();
        for source in [
            "CREATE FULLTEXT INDEX search_text ON rows (value WEIGHT 2)",
            "CREATE EDGE TYPE analytics.links (id INTEGER PRIMARY KEY, from_id INTEGER NOT NULL, to_id INTEGER NOT NULL) FROM public.rows(from_id) TO archive.rows(to_id)",
            "CREATE FUNCTION touch_new() RETURNS TRIGGER LANGUAGE CORE_SQL AS $$ BEGIN SET NEW.value = 'analytics.rows'; RETURN NEW; END $$",
            "CREATE TRIGGER touch_before BEFORE UPDATE ON analytics.rows FOR EACH ROW ORDER 1 EXECUTE FUNCTION touch_new()",
        ] {
            assert!(try_execute(&mut tx, source).unwrap().is_some(), "{source}");
        }
        let table = tx.table("analytics.rows").unwrap();
        assert_eq!(table.search[0].name, "search_text");
        assert_eq!(table.search[0].fields["value"], 2.0);
        let edge = tx.table("analytics.links").unwrap().edge.unwrap();
        assert_eq!(edge.from_table, "rows");
        assert_eq!(edge.to_table, "archive.rows");
        assert_eq!(edge.from_columns, vec!["from_id"]);
        let catalog = tx.admin_catalog().unwrap();
        assert_eq!(catalog.routines[0].name, "touch_new");
        assert_eq!(catalog.triggers[0].table, "analytics.rows");
        assert_eq!(catalog.triggers[0].routine, "touch_new");
        assert!(
            matches!(&catalog.routines[0].body[0],Instruction::SetNew{field,value} if field=="value" && value==&Expr::Literal(Value::Text("analytics.rows".into())))
        );
        tx.commit("definitions").unwrap();
        for source in [
            "CREATE PROCEDURE bad(\"argument.path\" TEXT) LANGUAGE CORE_SQL AS $$ BEGIN RETURN 'unchanged'; END $$",
            "CREATE PROCEDURE bad() LANGUAGE CORE_SQL AS $$ BEGIN LET \"variable.path\" = 1; END $$",
            "CREATE PROCEDURE bad() LANGUAGE CORE_SQL AS $$ BEGIN FOR item IN database.analytics.rows LOOP RETURN item.value; END LOOP; END $$",
            "CREATE PROCEDURE bad() LANGUAGE CORE_SQL AS $$ BEGIN FOR item IN \"analytics.rows\" LOOP RETURN item.value; END LOOP; END $$",
        ] {
            let mut tx = db.begin(&admin).unwrap();
            assert!(try_execute(&mut tx, source).is_err(), "{source}");
        }
    }
}
