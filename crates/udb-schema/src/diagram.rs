//! Diagrams of a schema, as Mermaid text or a draw.io file: the entities (as an entity
//! relationship diagram or as UML classes), the use cases the access rules grant each role,
//! and for each model with rules, the sequence a request goes through.
//!
//! Each diagram is first built as plain data from the schema model and then written in a
//! format, so both formats always say the same thing.
use crate::model::StoragePolicy;
use crate::{
    ir::*,
    logic::{Event, RoutineKind, Stmt, condition_text, expr_text},
    owned::File,
    print::type_name,
};
use std::fmt::Write as _;

/// Every generated diagram file has this in its first line; only such a file is replaced.
pub const MARKER: &str = "@generated";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Mermaid,
    Drawio,
}
impl Format {
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "mermaid" => Some(Self::Mermaid),
            "drawio" => Some(Self::Drawio),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Er,
    Class,
    UseCase,
    Sequence,
}
impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Er, Kind::Class, Kind::UseCase, Kind::Sequence];
}

/// The diagrams a comma-separated list names, such as `"er, usecase"`, in the order given.
pub fn kinds(list: &str) -> std::result::Result<Vec<Kind>, String> {
    let mut out = Vec::new();
    for name in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        let kind = match name {
            "er" => Kind::Er,
            "class" => Kind::Class,
            "usecase" => Kind::UseCase,
            "sequence" => Kind::Sequence,
            _ => {
                return Err(format!(
                    "unknown diagram `{name}`; use er, class, usecase, sequence"
                ));
            }
        };
        if !out.contains(&kind) {
            out.push(kind);
        }
    }
    if out.is_empty() {
        return Err("no diagram named; use er, class, usecase, sequence".into());
    }
    Ok(out)
}

/// The diagram files for a schema. Mermaid: one `.mmd` file per diagram. draw.io: one
/// `schema.drawio` with a page per diagram. A diagram with nothing to show (use cases without
/// rules) is left out.
pub fn generate(schema: &Schema, format: Format, kinds: &[Kind]) -> Result<Vec<File>> {
    schema.validate()?;
    Ok(match format {
        Format::Mermaid => mermaid(schema, kinds),
        Format::Drawio => drawio(schema, kinds),
    })
}

// ---- What the diagrams say ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Card {
    One,
    ZeroOrOne,
    Many,
}

/// One relation, drawn once, from the side that holds the foreign key.
#[derive(Debug, PartialEq)]
struct Link {
    /// The referenced model.
    parent: String,
    /// The model holding the foreign key.
    child: String,
    parent_card: Card,
    child_card: Card,
    label: String,
}

fn links(schema: &Schema) -> Vec<Link> {
    let mut out = Vec::new();
    for model in &schema.models {
        for (name, relation) in model.relations().filter(|(_, r)| r.owns_key()) {
            out.push(Link {
                parent: relation.model.clone(),
                child: model.name.clone(),
                parent_card: match relation.arity {
                    Arity::Optional => Card::ZeroOrOne,
                    _ => Card::One,
                },
                child_card: match model.is_unique(&relation.fields) {
                    true => Card::ZeroOrOne,
                    false => Card::Many,
                },
                label: name.into(),
            });
        }
        if let Some(edge) = &model.edge {
            for (name, target) in [
                (&edge.from_name, &edge.from_model),
                (&edge.to_name, &edge.to_model),
            ] {
                out.push(Link {
                    parent: target.clone(),
                    child: model.name.clone(),
                    parent_card: Card::One,
                    child_card: Card::Many,
                    label: name.clone(),
                });
            }
        }
    }
    out
}

/// `PK`, `FK`, `UK` for a scalar field.
fn keys(model: &Model, field: &str) -> Vec<&'static str> {
    let has = |fields: &[String]| fields.iter().any(|f| f == field);
    let mut out = Vec::new();
    if has(&model.primary_key) {
        out.push("PK");
    }
    if model.relations().any(|(_, r)| has(&r.fields))
        || model
            .edge
            .as_ref()
            .is_some_and(|e| has(&e.from_fields) || has(&e.to_fields))
    {
        out.push("FK");
    }
    if model.primary_key != [field] && model.is_unique(&[field.to_string()]) {
        out.push("UK");
    }
    out
}

/// What kind of table a model is, beyond a plain durable one.
fn tags(model: &Model) -> Vec<&'static str> {
    let mut out = Vec::new();
    if model.edge.is_some() {
        out.push("edge");
    }
    if model.storage == StoragePolicy::MemoryOnly {
        out.push("memory");
    }
    if model.tenant {
        out.push("tenant");
    }
    if model.partition.is_some() {
        out.push("partitioned");
    }
    if model.shard.is_some() {
        out.push("sharded");
    }
    out
}

fn scalar_type(scalar: &Scalar) -> String {
    let nullable = if scalar.nullable { "?" } else { "" };
    format!("{}{nullable}", type_name(&scalar.ty))
}

/// One operation on one model that at least one rule allows.
struct Case {
    model: String,
    op: Op,
    /// A role a rule names, and that rule's conditions for this operation.
    grants: Vec<(String, String)>,
    /// Fields denied to roles for this operation.
    notes: Vec<String>,
}

fn title(case: &Case) -> String {
    let op = case.op.name();
    format!("{}{} {}", op[..1].to_uppercase(), &op[1..], case.model)
}

fn cases(schema: &Schema) -> Vec<Case> {
    let mut out = Vec::new();
    for model in &schema.models {
        for op in Op::ALL {
            let mut grants = Vec::new();
            for rule in model.rules.iter().filter(|r| r.ops.contains(&op)) {
                let mut parts: Vec<String> = rule.name.iter().cloned().collect();
                // `where` limits existing rows; `check` limits rows written.
                if let (Some(using), true) = (&rule.using, op != Op::Create) {
                    parts.push(format!("where {}", condition_text(using, &model.name)));
                }
                if let (Some(check), true) = (&rule.check, matches!(op, Op::Create | Op::Update)) {
                    parts.push(format!("check {}", condition_text(check, &model.name)));
                }
                let label = parts.join("; ");
                grants.extend(rule.roles.iter().map(|role| (role.clone(), label.clone())));
            }
            if grants.is_empty() {
                continue;
            }
            let mut notes = Vec::new();
            for (field, scalar) in model.scalars() {
                for deny in scalar.deny.iter().filter(|d| d.ops.contains(&op)) {
                    notes.push(format!("{field} denied to {}", deny.roles.join(", ")));
                }
            }
            out.push(Case {
                model: model.name.clone(),
                op,
                grants,
                notes,
            });
        }
    }
    out
}

struct Message {
    from: usize,
    to: usize,
    text: String,
    reply: bool,
}

/// What a request on one model goes through: who asks, the rule that lets it in, the
/// triggers the write fires.
struct Flow {
    model: String,
    /// The roles the model's rules name, then `Client` and `Database`.
    lanes: Vec<String>,
    messages: Vec<Message>,
}

/// The models a trigger body writes to, in order.
fn writes(body: &[Stmt], out: &mut Vec<String>) {
    for stmt in body {
        match stmt {
            Stmt::Insert { model, .. } => out.push(format!("insert {model}")),
            Stmt::Update { model, .. } => out.push(format!("update {model}")),
            Stmt::Delete { model, .. } => out.push(format!("delete {model}")),
            Stmt::Set { model, .. } => out.push(format!("set {model}")),
            Stmt::If {
                then, otherwise, ..
            } => {
                writes(then, out);
                writes(otherwise, out);
            }
            Stmt::For { body, .. }
            | Stmt::Range { body, .. }
            | Stmt::Batch { body, .. }
            | Stmt::AfterCommit(body) => writes(body, out),
            _ => {}
        }
    }
}

fn flows(schema: &Schema) -> Vec<Flow> {
    let cases = cases(schema);
    let mut out = Vec::new();
    for model in schema.models.iter().filter(|m| !m.rules.is_empty()) {
        let mut lanes: Vec<String> = schema
            .roles
            .iter()
            .filter(|role| {
                model
                    .rules
                    .iter()
                    .any(|rule| rule.roles.contains(&role.name))
            })
            .map(|role| role.name.clone())
            .collect();
        let (client, database) = (lanes.len(), lanes.len() + 1);
        let mut messages = Vec::new();
        let mut say = |from, to, text: String, reply| {
            messages.push(Message {
                from,
                to,
                text,
                reply,
            })
        };
        for case in cases.iter().filter(|c| c.model == model.name) {
            let request = format!("{} {}", case.op.name(), model.name);
            for (lane, role) in lanes.iter().enumerate() {
                if case.grants.iter().any(|(r, _)| r == role) {
                    say(lane, client, request.clone(), false);
                }
            }
            say(client, database, request, false);
            for (role, label) in &case.grants {
                let label = if label.is_empty() { "allowed" } else { label };
                say(database, database, format!("{role}: {label}"), false);
            }
            for note in &case.notes {
                say(database, database, note.clone(), false);
            }
            let event = match case.op {
                Op::Read => None,
                Op::Create => Some((Event::Insert, "insert")),
                Op::Update => Some((Event::Update, "update")),
                Op::Delete => Some((Event::Delete, "delete")),
            };
            // Before triggers, the write itself, then after triggers.
            for wanted in [true, false] {
                for routine in &schema.routines {
                    let RoutineKind::Trigger {
                        before,
                        events,
                        model: on,
                        when,
                    } = &routine.kind
                    else {
                        continue;
                    };
                    let Some((event, word)) = event else { continue };
                    if *before != wanted || *on != model.name || !events.contains(&event) {
                        continue;
                    }
                    let timing = if *before { "before" } else { "after" };
                    let when = when
                        .as_ref()
                        .map(|w| format!(" when {}", expr_text(w)))
                        .unwrap_or_default();
                    say(
                        database,
                        database,
                        format!("{timing} {word}: trigger {}{when}", routine.name),
                        false,
                    );
                    let mut written = Vec::new();
                    writes(&routine.body, &mut written);
                    for write in written {
                        say(
                            database,
                            database,
                            format!("{}: {write}", routine.name),
                            false,
                        );
                    }
                }
            }
            let answer = if case.op == Op::Read { "rows" } else { "done" };
            say(database, client, answer.into(), true);
        }
        lanes.extend(["Client".to_string(), "Database".to_string()]);
        out.push(Flow {
            model: model.name.clone(),
            lanes,
            messages,
        });
    }
    out
}

// ---- Mermaid ----

/// Text for a Mermaid label: its own escapes for the characters Mermaid reads as syntax.
fn mm(text: &str) -> String {
    text.replace('#', "#35;")
        .replace(';', "#59;")
        .replace('"', "#quot;")
}

fn mermaid(schema: &Schema, kinds: &[Kind]) -> Vec<File> {
    let mut out = Vec::new();
    let mut file = |path: String, body: String| {
        out.push(File {
            path,
            body: format!("%% {MARKER} by udb from the schema; do not edit\n{body}"),
        })
    };
    for kind in kinds {
        match kind {
            Kind::Er => file("er.mmd".into(), mermaid_er(schema)),
            Kind::Class => file("class.mmd".into(), mermaid_class(schema)),
            Kind::UseCase => {
                let cases = cases(schema);
                if !cases.is_empty() {
                    file("usecase.mmd".into(), mermaid_usecase(schema, &cases));
                }
            }
            Kind::Sequence => {
                for flow in flows(schema) {
                    file(
                        format!("sequence-{}.mmd", flow.model),
                        mermaid_sequence(&flow),
                    );
                }
            }
        }
    }
    out
}

fn mermaid_er(schema: &Schema) -> String {
    let mut out = "erDiagram\n".to_string();
    for model in &schema.models {
        let _ = writeln!(out, "    {} {{", model.name);
        for (name, scalar) in model.scalars() {
            // An attribute type is one plain word; the full type goes in the comment.
            let full = scalar_type(scalar);
            let word: String = full
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let keys = keys(model, name).join(", ");
            let _ = write!(out, "        {word} {name}");
            if !keys.is_empty() {
                let _ = write!(out, " {keys}");
            }
            if word != full {
                let _ = write!(out, " \"{}\"", mm(&full));
            }
            out.push('\n');
        }
        out.push_str("    }\n");
    }
    for link in links(schema) {
        let left = match link.parent_card {
            Card::One => "||",
            Card::ZeroOrOne => "|o",
            Card::Many => "}o",
        };
        let right = match link.child_card {
            Card::One => "||",
            Card::ZeroOrOne => "o|",
            Card::Many => "o{",
        };
        let _ = writeln!(
            out,
            "    {} {left}--{right} {} : \"{}\"",
            link.parent, link.child, link.label
        );
    }
    out
}

fn multiplicity(card: Card) -> &'static str {
    match card {
        Card::One => "1",
        Card::ZeroOrOne => "0..1",
        Card::Many => "*",
    }
}

fn mermaid_class(schema: &Schema) -> String {
    // Mermaid reads `(` in a member as a method; `~` is its bracket for type parameters.
    let ty = |text: String| text.replace(['(', ')'], "~");
    let mut out = "classDiagram\n".to_string();
    for item in &schema.enums {
        let _ = writeln!(out, "    class {} {{\n        <<enumeration>>", item.name);
        for value in &item.values {
            let _ = writeln!(out, "        {value}");
        }
        out.push_str("    }\n");
    }
    for item in &schema.types {
        let _ = writeln!(out, "    class {} {{\n        <<type>>", item.name);
        for field in &item.fields {
            let nullable = if field.nullable { "?" } else { "" };
            let _ = writeln!(
                out,
                "        +{}{nullable} {}",
                ty(type_name(&field.ty)),
                field.name
            );
        }
        out.push_str("    }\n");
    }
    for model in &schema.models {
        let _ = writeln!(out, "    class {} {{", model.name);
        let tags = tags(model);
        if !tags.is_empty() {
            let _ = writeln!(out, "        <<{}>>", tags.join(", "));
        }
        for (name, scalar) in model.scalars() {
            let _ = writeln!(out, "        +{} {name}", ty(scalar_type(scalar)));
        }
        out.push_str("    }\n");
    }
    for link in links(schema) {
        let _ = writeln!(
            out,
            "    {} \"{}\" <-- \"{}\" {} : {}",
            link.parent,
            multiplicity(link.parent_card),
            multiplicity(link.child_card),
            link.child,
            link.label
        );
    }
    out
}

fn mermaid_usecase(schema: &Schema, cases: &[Case]) -> String {
    // Mermaid has no use case diagram; a flowchart draws one: actors as circles, use cases
    // as rounded nodes inside the system's box.
    let mut out = "flowchart LR\n".to_string();
    for role in &schema.roles {
        let _ = writeln!(out, "    role_{0}(({0}))", role.name);
    }
    for role in &schema.roles {
        for parent in &role.parents {
            let _ = writeln!(out, "    role_{} -. inherits .-> role_{parent}", role.name);
        }
    }
    out.push_str("    subgraph system [Schema]\n");
    for case in cases {
        let mut text = mm(&title(case));
        for note in &case.notes {
            let _ = write!(text, "<br/>{}", mm(note));
        }
        let _ = writeln!(
            out,
            "        {}_{}([\"{text}\"])",
            case.model,
            case.op.name()
        );
    }
    out.push_str("    end\n");
    for case in cases {
        for (role, label) in &case.grants {
            let arrow = match label.is_empty() {
                true => "-->".to_string(),
                false => format!("-- \"{}\" -->", mm(label)),
            };
            let _ = writeln!(
                out,
                "    role_{role} {arrow} {}_{}",
                case.model,
                case.op.name()
            );
        }
    }
    out
}

fn mermaid_sequence(flow: &Flow) -> String {
    let mut out = "sequenceDiagram\n".to_string();
    let roles = flow.lanes.len() - 2;
    for (index, lane) in flow.lanes.iter().enumerate() {
        let kind = if index < roles {
            "actor"
        } else {
            "participant"
        };
        let _ = writeln!(out, "    {kind} p{index} as {lane}");
    }
    for message in &flow.messages {
        let arrow = if message.reply { "-->>" } else { "->>" };
        let _ = writeln!(
            out,
            "    p{}{arrow}p{}: {}",
            message.from,
            message.to,
            mm(&message.text)
        );
    }
    out
}

// ---- draw.io ----

/// Text for an XML attribute. A line break is kept as one.
fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\n', "&#10;")
}

/// One page of a draw.io file. Cells `0` and `1` are the root and the layer every page has.
struct Page {
    name: String,
    cells: String,
    next: usize,
}

type Point = (i32, i32);

impl Page {
    fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            cells: String::new(),
            next: 2,
        }
    }
    fn id(&mut self) -> usize {
        self.next += 1;
        self.next - 1
    }
    /// A shape. Labels are plain text (no `html=1`), so only XML escaping applies.
    fn shape(&mut self, value: &str, style: &str, parent: usize, at: [i32; 4]) -> usize {
        let id = self.id();
        let [x, y, w, h] = at;
        let _ = writeln!(
            self.cells,
            "<mxCell id=\"{id}\" value=\"{}\" style=\"{style}\" vertex=\"1\" parent=\"{parent}\">\
             <mxGeometry x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" as=\"geometry\"/></mxCell>",
            xml(value)
        );
        id
    }
    /// A line between two shapes.
    fn connect(&mut self, value: &str, style: &str, source: usize, target: usize) -> usize {
        let id = self.id();
        let _ = writeln!(
            self.cells,
            "<mxCell id=\"{id}\" value=\"{}\" style=\"{style}\" edge=\"1\" parent=\"1\" \
             source=\"{source}\" target=\"{target}\"><mxGeometry relative=\"1\" as=\"geometry\"/></mxCell>",
            xml(value)
        );
        id
    }
    /// A line between two points, through `via`.
    fn line(&mut self, value: &str, style: &str, from: Point, to: Point, via: &[Point]) {
        let id = self.id();
        let mut points = String::new();
        if !via.is_empty() {
            points.push_str("<Array as=\"points\">");
            for (x, y) in via {
                let _ = write!(points, "<mxPoint x=\"{x}\" y=\"{y}\"/>");
            }
            points.push_str("</Array>");
        }
        let _ = writeln!(
            self.cells,
            "<mxCell id=\"{id}\" value=\"{}\" style=\"{style}\" edge=\"1\" parent=\"1\">\
             <mxGeometry relative=\"1\" as=\"geometry\">\
             <mxPoint x=\"{}\" y=\"{}\" as=\"sourcePoint\"/>\
             <mxPoint x=\"{}\" y=\"{}\" as=\"targetPoint\"/>{points}</mxGeometry></mxCell>",
            xml(value),
            from.0,
            from.1,
            to.0,
            to.1
        );
    }
    /// A label at one end of a line: `end` is -1 at the source, 1 at the target.
    fn end_label(&mut self, value: &str, line: usize, end: i32) {
        let id = self.id();
        let _ = writeln!(
            self.cells,
            "<mxCell id=\"{id}\" value=\"{}\" style=\"edgeLabel;resizable=0;\" vertex=\"1\" \
             connectable=\"0\" parent=\"{line}\"><mxGeometry x=\"{end}\" relative=\"1\" \
             as=\"geometry\"/></mxCell>",
            xml(value)
        );
    }
}

const BOX: &str = "swimlane;fontStyle=1;childLayout=stackLayout;horizontal=1;startSize=26;\
                   horizontalStack=0;resizeParent=1;resizeParentMax=0;resizeLast=0;\
                   collapsible=0;marginBottom=0;";
const ROW: &str = "text;strokeColor=none;fillColor=none;align=left;verticalAlign=middle;\
                   spacingLeft=6;spacingRight=6;overflow=hidden;rotatable=0;\
                   points=[[0,0.5],[1,0.5]];portConstraint=eastwest;";
const BOX_WIDTH: i32 = 240;
const ROW_HEIGHT: i32 = 22;

fn drawio(schema: &Schema, kinds: &[Kind]) -> Vec<File> {
    let mut pages = Vec::new();
    for kind in kinds {
        match kind {
            Kind::Er => pages.push(drawio_entities(schema, false)),
            Kind::Class => pages.push(drawio_entities(schema, true)),
            Kind::UseCase => {
                let cases = cases(schema);
                if !cases.is_empty() {
                    pages.push(drawio_usecase(schema, &cases));
                }
            }
            Kind::Sequence => pages.extend(flows(schema).iter().map(drawio_sequence)),
        }
    }
    if pages.is_empty() {
        return Vec::new();
    }
    let mut body = format!("<mxfile host=\"udb\" generated=\"{MARKER}\">\n");
    for (index, page) in pages.iter().enumerate() {
        let _ = write!(
            body,
            "<diagram id=\"page-{}\" name=\"{}\">\n<mxGraphModel>\n<root>\n<mxCell id=\"0\"/>\n\
             <mxCell id=\"1\" parent=\"0\"/>\n{}</root>\n</mxGraphModel>\n</diagram>\n",
            index + 1,
            xml(&page.name),
            page.cells
        );
    }
    body.push_str("</mxfile>\n");
    vec![File {
        path: "schema.drawio".into(),
        body,
    }]
}

/// The entities as tables with crow's-foot ends, or (`class`) as UML classes with
/// multiplicities, enums and JSON types included.
fn drawio_entities(schema: &Schema, class: bool) -> Page {
    let mut page = Page::new(if class { "Classes" } else { "Entities" });
    // Each box: its header, its rows, and the model it stands for.
    let mut boxes: Vec<(String, Vec<String>)> = Vec::new();
    if class {
        for item in &schema.enums {
            boxes.push((format!("«enumeration»\n{}", item.name), item.values.clone()));
        }
        for item in &schema.types {
            let rows = item.fields.iter().map(|field| {
                let nullable = if field.nullable { "?" } else { "" };
                format!("{}: {}{nullable}", field.name, type_name(&field.ty))
            });
            boxes.push((format!("«type»\n{}", item.name), rows.collect()));
        }
    }
    let first_model = boxes.len();
    for model in &schema.models {
        let tags = tags(model);
        let header = match tags.is_empty() {
            true => model.name.clone(),
            false => format!("«{}»\n{}", tags.join(", "), model.name),
        };
        let rows = model.scalars().map(|(name, scalar)| {
            let keys = keys(model, name).join(",");
            match (class, keys.is_empty()) {
                (true, _) => format!("{name}: {}", scalar_type(scalar)),
                (false, true) => format!("{name}  {}", scalar_type(scalar)),
                (false, false) => format!("{name}  {}  [{keys}]", scalar_type(scalar)),
            }
        });
        boxes.push((header, rows.collect()));
    }
    // ponytail: a plain grid; draw.io keeps no layout engine in the file. Rearrange by hand
    // or with Arrange > Layout.
    let columns = (boxes.len() as f64).sqrt().ceil().max(1.0) as usize;
    let mut ids = Vec::new();
    let (mut y, mut tallest) = (40, 0);
    for (index, (header, rows)) in boxes.iter().enumerate() {
        if index % columns == 0 && index > 0 {
            y += tallest + 60;
            tallest = 0;
        }
        let head = if header.contains('\n') { 40 } else { 26 };
        let height = head + ROW_HEIGHT * rows.len() as i32;
        tallest = tallest.max(height);
        let x = 40 + (index % columns) as i32 * (BOX_WIDTH + 100);
        let style = BOX.replace("startSize=26", &format!("startSize={head}"));
        let id = page.shape(header, &style, 1, [x, y, BOX_WIDTH, height]);
        for (row, text) in rows.iter().enumerate() {
            let at = [0, head + ROW_HEIGHT * row as i32, BOX_WIDTH, ROW_HEIGHT];
            page.shape(text, ROW, id, at);
        }
        ids.push(id);
    }
    let cell = |name: &str| {
        let index = schema.models.iter().position(|m| m.name == name);
        index.map(|index| ids[first_model + index])
    };
    for link in links(schema) {
        let (Some(parent), Some(child)) = (cell(&link.parent), cell(&link.child)) else {
            continue;
        };
        if class {
            let line = page.connect(&link.label, "endArrow=none;", parent, child);
            page.end_label(multiplicity(link.parent_card), line, -1);
            page.end_label(multiplicity(link.child_card), line, 1);
        } else {
            let end = |card| match card {
                Card::One => "ERmandOne",
                Card::ZeroOrOne => "ERzeroToOne",
                Card::Many => "ERzeroToMany",
            };
            let style = format!(
                "edgeStyle=entityRelationEdgeStyle;startArrow={};endArrow={};startFill=0;endFill=0;",
                end(link.parent_card),
                end(link.child_card)
            );
            page.connect(&link.label, &style, parent, child);
        }
    }
    page
}

/// Actors down the left; inside the system's box, a row per model and a column per operation.
fn drawio_usecase(schema: &Schema, cases: &[Case]) -> Page {
    const ACTOR: &str =
        "shape=umlActor;verticalLabelPosition=bottom;verticalAlign=top;outlineConnect=0;";
    let mut page = Page::new("Use cases");
    let mut actors = Vec::new();
    for (index, role) in schema.roles.iter().enumerate() {
        let at = [40, 60 + index as i32 * 140, 30, 60];
        actors.push((role.name.as_str(), page.shape(&role.name, ACTOR, 1, at)));
    }
    let actor = |name: &str| actors.iter().find(|(n, _)| *n == name).map(|(_, id)| *id);
    for role in &schema.roles {
        for parent in &role.parents {
            if let (Some(from), Some(to)) = (actor(&role.name), actor(parent)) {
                page.connect("", "endArrow=block;endFill=0;endSize=12;", from, to);
            }
        }
    }
    let mut models: Vec<&str> = Vec::new();
    for case in cases {
        if !models.contains(&case.model.as_str()) {
            models.push(&case.model);
        }
    }
    let (width, height) = (200, 70);
    let system = page.shape(
        "Schema",
        "swimlane;startSize=26;collapsible=0;",
        1,
        [
            320,
            20,
            40 + 4 * (width + 40),
            66 + models.len() as i32 * (height + 30),
        ],
    );
    for case in cases {
        let row = models.iter().position(|m| *m == case.model).unwrap_or(0) as i32;
        let column = Op::ALL.iter().position(|op| *op == case.op).unwrap_or(0) as i32;
        let mut text = title(case);
        for note in &case.notes {
            let _ = write!(text, "\n{note}");
        }
        let at = [
            40 + column * (width + 40),
            46 + row * (height + 30),
            width,
            height,
        ];
        let oval = page.shape(&text, "ellipse;whiteSpace=wrap;", system, at);
        for (role, label) in &case.grants {
            if let Some(from) = actor(role) {
                page.connect(label, "endArrow=none;", from, oval);
            }
        }
    }
    page
}

fn drawio_sequence(flow: &Flow) -> Page {
    const LIFELINE: &str = "shape=umlLifeline;perimeter=lifelinePerimeter;container=1;\
                            collapsible=0;recursiveResize=0;outlineConnect=0;size=40;";
    let (width, gap, step) = (140, 260, 40);
    let mut page = Page::new(format!("Access: {}", flow.model));
    let height = 100 + step * flow.messages.len() as i32;
    for (index, lane) in flow.lanes.iter().enumerate() {
        page.shape(
            lane,
            LIFELINE,
            1,
            [40 + index as i32 * gap, 40, width, height],
        );
    }
    let centre = |lane: usize| 40 + lane as i32 * gap + width / 2;
    for (index, message) in flow.messages.iter().enumerate() {
        let y = 110 + step * index as i32;
        let (from, to) = (centre(message.from), centre(message.to));
        if message.from == message.to {
            // A message to itself: out to the right and back, the text beside it.
            page.line(
                &message.text,
                "endArrow=block;endFill=1;align=left;labelPosition=right;",
                (from, y),
                (from, y + 16),
                &[(from + 30, y), (from + 30, y + 16)],
            );
        } else {
            let style = match message.reply {
                true => "endArrow=open;dashed=1;verticalAlign=bottom;",
                false => "endArrow=block;endFill=1;verticalAlign=bottom;",
            };
            page.line(&message.text, style, (from, y), (to, y), &[]);
        }
    }
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOP: &str = r#"
role customer
role staff
role admin inherits staff
role auditor

auth {
  userId Int
}

enum Tier { standard gold }

model Customer {
  id    Int  @id
  email Text @unique @deny(read, customer)
  tier  Tier @default(standard)
  profile Profile?
  orders  Order[]
  @@allow(read, customer, where: id == auth.userId)
  @@allow(all, staff)
}

model Profile {
  id         Int @id
  customerId Int @unique
  customer   Customer @relation(fields: [customerId], references: [id])
}

model Category {
  id       Int  @id
  parentId Int?
  parent   Category?  @relation("tree", fields: [parentId], references: [id], onDelete: SetNull)
  children Category[] @relation("tree")
}

model Order {
  id         Int  @id
  customerId Int
  note       Text
  customer   Customer @relation(fields: [customerId], references: [id])
  @@allow(create, customer, check: customerId == auth.userId && note != "<b>")
  @@allow(all, staff)
}

model Log {
  id      Uuid @id @default(uuid())
  orderId Int
}

model Follows {
  followerId Int
  followeeId Int
  follower   Customer @edge(from, fields: [followerId], references: [id], onDelete: Cascade)
  followee   Customer @edge(to, fields: [followeeId], references: [id], onDelete: Cascade)
  @@id([followerId, followeeId])
}

trigger stamp before insert on Order {
  new.note = "new"
}

trigger audit after update, delete on Order when (old.id > 0) {
  if (old.id > 1) {
    insert Log { orderId: old.id }
  }
}
"#;

    fn shop() -> Schema {
        crate::parse(SHOP).unwrap()
    }

    fn link(parent: &str, child: &str, parent_card: Card, child_card: Card, label: &str) -> Link {
        Link {
            parent: parent.into(),
            child: child.into(),
            parent_card,
            child_card,
            label: label.into(),
        }
    }

    #[test]
    fn each_relation_is_one_link_from_the_side_holding_the_key() {
        use Card::*;
        assert_eq!(
            links(&shop()),
            [
                // A unique foreign key is one to one; the back-reference adds nothing.
                link("Customer", "Profile", One, ZeroOrOne, "customer"),
                // A nullable self reference; `children` adds nothing.
                link("Category", "Category", ZeroOrOne, Many, "parent"),
                link("Customer", "Order", One, Many, "customer"),
                // An edge model links to each of its ends.
                link("Customer", "Follows", One, Many, "follower"),
                link("Customer", "Follows", One, Many, "followee"),
            ]
        );
        let er = mermaid_er(&shop());
        assert!(
            er.contains("Customer ||--o| Profile : \"customer\""),
            "{er}"
        );
        assert!(er.contains("Category |o--o{ Category : \"parent\""), "{er}");
        assert!(er.contains("Int followerId PK, FK\n"), "{er}");
        assert!(er.contains("Text email UK\n"), "{er}");
        assert!(er.contains("Int parentId FK \"Int?\"\n"), "{er}");
        let class = mermaid_class(&shop());
        assert!(
            class.contains("Customer \"1\" <-- \"0..1\" Profile : customer"),
            "{class}"
        );
        assert!(
            class.contains("class Tier {\n        <<enumeration>>\n        standard\n"),
            "{class}"
        );
        assert!(
            class.contains("class Follows {\n        <<edge>>\n"),
            "{class}"
        );
    }

    #[test]
    fn use_cases_are_exactly_what_the_rules_grant() {
        type Found = (String, Vec<(String, String)>, Vec<String>);
        let found: Vec<Found> = cases(&shop())
            .iter()
            .map(|c| (title(c), c.grants.clone(), c.notes.clone()))
            .collect();
        let grant = |role: &str, label: &str| (role.to_string(), label.to_string());
        let staff = || vec![grant("staff", "")];
        assert_eq!(
            found,
            [
                (
                    "Read Customer".to_string(),
                    vec![
                        grant("customer", "where id == auth.userId"),
                        grant("staff", "")
                    ],
                    vec!["email denied to customer".to_string()]
                ),
                ("Create Customer".into(), staff(), vec![]),
                ("Update Customer".into(), staff(), vec![]),
                ("Delete Customer".into(), staff(), vec![]),
                ("Read Order".into(), staff(), vec![]),
                (
                    "Create Order".into(),
                    vec![
                        grant(
                            "customer",
                            "check customerId == auth.userId && note != \"<b>\""
                        ),
                        grant("staff", "")
                    ],
                    vec![]
                ),
                ("Update Order".into(), staff(), vec![]),
                ("Delete Order".into(), staff(), vec![]),
            ]
        );
        let text = mermaid_usecase(&shop(), &cases(&shop()));
        // A role inherits by an arrow to its parent, not by repeating the parent's grants.
        assert!(
            text.contains("role_admin -. inherits .-> role_staff"),
            "{text}"
        );
        assert!(!text.contains("role_admin -->"), "{text}");
        // A role no rule names is an actor with no use case.
        assert!(text.contains("role_auditor((auditor))"), "{text}");
        assert_eq!(text.matches("role_auditor").count(), 1, "{text}");
        assert!(
            text.contains("note != #quot;<b>#quot;\" --> Order_create"),
            "{text}"
        );
    }

    #[test]
    fn a_sequence_shows_a_trigger_only_for_the_writes_that_fire_it() {
        let flows = flows(&shop());
        let models: Vec<&str> = flows.iter().map(|f| f.model.as_str()).collect();
        // Only models with rules have a request to show.
        assert_eq!(models, ["Customer", "Order"]);
        let order = &flows[1];
        assert_eq!(order.lanes, ["customer", "staff", "Client", "Database"]);
        // The messages between one request reaching the database and its answer.
        let inside = |request: &str| -> Vec<&str> {
            let texts: Vec<&str> = order.messages.iter().map(|m| m.text.as_str()).collect();
            let start = texts.iter().rposition(|t| *t == request).unwrap();
            let end = start
                + texts[start..]
                    .iter()
                    .position(|t| *t == "done" || *t == "rows")
                    .unwrap();
            texts[start + 1..end].to_vec()
        };
        assert_eq!(inside("read Order"), ["staff: allowed"]);
        assert_eq!(
            inside("create Order"),
            [
                "customer: check customerId == auth.userId && note != \"<b>\"",
                "staff: allowed",
                "before insert: trigger stamp"
            ]
        );
        let audit = "trigger audit when old.id > 0";
        assert_eq!(
            inside("update Order"),
            [
                "staff: allowed",
                &format!("after update: {audit}"),
                "audit: insert Log"
            ]
        );
        assert_eq!(
            inside("delete Order"),
            [
                "staff: allowed",
                &format!("after delete: {audit}"),
                "audit: insert Log"
            ]
        );
        let text = mermaid_sequence(order);
        assert!(
            text.contains(
                "    actor p0 as customer\n    actor p1 as staff\n    participant p2 as Client\n"
            ),
            "{text}"
        );
        assert!(text.contains("    p3-->>p2: done\n"), "{text}");
    }

    /// Every attribute value of `name` in a draw.io file.
    fn attributes<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
        let open = format!(" {name}=\"");
        text.match_indices(&open)
            .map(|(at, _)| {
                let rest = &text[at + open.len()..];
                &rest[..rest.find('"').unwrap()]
            })
            .collect()
    }

    #[test]
    fn a_drawio_file_is_well_formed_and_says_the_same_as_mermaid() {
        let files = generate(&shop(), Format::Drawio, &Kind::ALL).unwrap();
        assert_eq!(files.len(), 1);
        let (path, body) = (&files[0].path, &files[0].body);
        assert_eq!(path, "schema.drawio");
        assert!(body.lines().next().unwrap().contains(MARKER));
        // Schema text never becomes markup.
        assert!(
            body.contains(
                "value=\"check customerId == auth.userId &amp;&amp; note != &quot;&lt;b&gt;&quot;\""
            ),
            "{body}"
        );
        assert_eq!(
            attributes(body, "name"),
            [
                "Entities",
                "Classes",
                "Use cases",
                "Access: Customer",
                "Access: Order"
            ]
        );
        for page in body.split("<diagram ").skip(1) {
            let ids = attributes(page, "id");
            let unique: std::collections::BTreeSet<&str> = ids.iter().copied().collect();
            assert_eq!(ids.len(), unique.len(), "an id is used twice");
            for name in ["parent", "source", "target"] {
                for id in attributes(page, name) {
                    assert!(unique.contains(id), "{name} {id} is no cell");
                }
            }
            assert_eq!(
                page.matches("<mxCell ").count(),
                page.matches("</mxCell>").count() + 2
            );
        }
        // Five links on the entity page, five on the class page.
        assert_eq!(body.matches("edgeStyle=entityRelationEdgeStyle").count(), 5);
        assert_eq!(
            body.matches("startArrow=ERzeroToOne;endArrow=ERzeroToMany")
                .count(),
            1
        );
        // The same grants as the Mermaid use case diagram: one line each.
        let grants: usize = cases(&shop()).iter().map(|c| c.grants.len()).sum();
        let usecase = body.split("<diagram ").nth(3).unwrap();
        assert_eq!(usecase.matches("style=\"endArrow=none;\"").count(), grants);
    }

    #[test]
    fn output_is_stable_and_only_the_diagrams_asked_for() {
        let schema = shop();
        for format in [Format::Mermaid, Format::Drawio] {
            assert_eq!(
                generate(&schema, format, &Kind::ALL).unwrap(),
                generate(&schema, format, &Kind::ALL).unwrap()
            );
        }
        let paths = |list: &str| -> Vec<String> {
            let files = generate(&schema, Format::Mermaid, &kinds(list).unwrap()).unwrap();
            assert!(
                files
                    .iter()
                    .all(|f| f.body.lines().next().unwrap().contains(MARKER))
            );
            files.into_iter().map(|f| f.path).collect()
        };
        assert_eq!(paths("usecase, er,usecase"), ["usecase.mmd", "er.mmd"]);
        assert_eq!(
            paths("sequence"),
            ["sequence-Customer.mmd", "sequence-Order.mmd"]
        );
        assert!(
            kinds("er, flow")
                .unwrap_err()
                .contains("unknown diagram `flow`")
        );
        assert!(kinds(" , ").is_err());
        // Without rules there is no use case or sequence to draw, and no empty file.
        let plain = crate::parse("model A {\n  id Int @id\n}\n").unwrap();
        let none = [Kind::UseCase, Kind::Sequence];
        assert!(generate(&plain, Format::Mermaid, &none).unwrap().is_empty());
        assert!(generate(&plain, Format::Drawio, &none).unwrap().is_empty());
    }
}
