/// Tree-sitter grammar for Unified DB schema files (`.udb`).
/// Mirrors the tokenizer and parser in crates/udb-schema/src/parse.rs, which is the
/// authority. Which attributes, arguments and types are valid is checked there, not here.

const commaSep = (rule) => optional(commaSep1(rule));
const commaSep1 = (rule) => seq(rule, repeat(seq(",", rule)));

// Binding strength of the routine language's operators, loosest first.
const PREC = { or: 1, and: 2, compare: 3, add: 4, multiply: 5, unary: 6, member: 7 };

export default grammar({
  name: "udb",

  word: ($) => $.identifier,
  extras: ($) => [/\s/, $.comment],
  // An argument such as `where: total > 0` holds a condition; a plain value looks the same
  // until an operator follows.
  conflicts: ($) => [
    [$.call, $.call_expression],
    // `(row)` starts a function when `=>` follows, and is a value in parentheses otherwise.
    [$.lambda, $._expression],
  ],
  // `{}` after `=>` is an empty block, not an empty record.
  precedences: ($) => [[$.block, $.record]],

  rules: {
    source_file: ($) =>
      repeat(
        choice(
          $.enum_declaration,
          $.type_declaration,
          $.model_declaration,
          $.fn_declaration,
          $.function_declaration,
          $.procedure_declaration,
          $.trigger_declaration,
          $.action_declaration,
          $.generator_declaration,
          $.datasource_declaration,
          $.import_declaration,
          $.role_declaration,
          $.auth_declaration,
          $.policy_declaration,
        ),
      ),

    // `import { Money, nanoid } from "./billing.udb"`
    import_declaration: ($) =>
      seq("import", "{", commaSep1(field("name", $.identifier)), "}", "from", field("path", $.string)),

    // `generator go { output "./db" package "db" }`
    generator_declaration: ($) =>
      seq("generator", field("name", $.identifier), "{", repeat($.generator_setting), "}"),
    generator_setting: ($) => seq(field("key", $.identifier), field("value", $.string)),
    // `datasource db { provider "postgresql"  version "17"  url env("DATABASE_URL") }`
    datasource_declaration: ($) =>
      seq("datasource", field("name", $.identifier), "{", repeat($.datasource_setting), "}"),
    datasource_setting: ($) =>
      seq(
        field("key", $.identifier),
        field("value", choice($.string, seq(alias("env", $.identifier), "(", $.string, ")"))),
      ),

    // ---- access: roles, per-transaction values and rules ----

    // `role admin inherits staff, support`
    role_declaration: ($) =>
      seq("role", field("name", $.identifier), optional(seq("inherits", commaSep1(field("parent", $.identifier))))),
    // `auth { userId Int }`, or `auth from User { userId = id  role = role }`
    auth_declaration: ($) =>
      choice(
        seq("auth", "{", repeat($.field), "}"),
        seq("auth", "from", field("model", $.identifier), "{", repeat($.auth_binding), "}"),
      ),
    auth_binding: ($) => seq(field("name", $.identifier), "=", field("field", $.identifier)),
    // `policy ownOrders on Order { roles customer  allow read, update  where customerId == auth.userId }`
    policy_declaration: ($) =>
      seq(
        "policy",
        field("name", $.identifier),
        "on",
        field("model", $.identifier),
        "{",
        repeat($.policy_setting),
        "}",
      ),
    policy_setting: ($) =>
      choice(
        seq(field("key", "roles"), commaSep1(field("role", $.identifier))),
        seq(field("key", "allow"), commaSep1(field("operation", $.identifier))),
        seq(field("key", choice("where", "check")), field("condition", $._expression)),
      ),

    // ---- routines: functions, procedures, triggers and actions in the schema's own language ----

    // `fn name(…)[: Type] { … }`, with `@procedure`, `@trigger(…)` or `@action` before it.
    // The four keyword declarations below are the older forms.
    fn_declaration: ($) =>
      seq(
        optional(field("attribute", $.routine_attribute)),
        "fn",
        field("name", $.identifier),
        field("parameters", $.parameters),
        optional(seq(":", field("returns", $.type))),
        field("body", $.block),
      ),
    // `@trigger(after, [insert, update], on: Order, when: old.total != new.total)`
    routine_attribute: ($) =>
      seq(
        "@",
        field("name", alias(choice("procedure", "trigger", "action", $.identifier), $.identifier)),
        optional(seq("(", commaSep($.routine_argument), ")")),
      ),
    routine_argument: ($) =>
      choice(
        field("timing", choice("before", "after")),
        seq("[", commaSep1(field("event", $.trigger_event)), "]"),
        seq(field("key", alias(choice("on", "in"), $.identifier)), ":", field("value", $.identifier)),
        seq(field("key", alias("when", $.identifier)), ":", field("condition", $._expression)),
      ),

    function_declaration: ($) =>
      seq(
        "function",
        field("name", $.identifier),
        field("parameters", $.parameters),
        ":",
        field("returns", $.type),
        field("body", $.block),
      ),
    procedure_declaration: ($) =>
      seq("procedure", field("name", $.identifier), field("parameters", $.parameters), field("body", $.block)),
    trigger_declaration: ($) =>
      seq(
        "trigger",
        field("name", $.identifier),
        field("timing", choice("before", "after")),
        commaSep1(field("event", $.trigger_event)),
        "on",
        field("model", $.identifier),
        optional(seq("when", "(", field("condition", $._expression), ")")),
        field("body", $.block),
      ),
    // `action signIn(id: Int): Customer { … }`: run by a client; the result is optional.
    action_declaration: ($) =>
      seq(
        "action",
        field("name", $.identifier),
        field("parameters", $.parameters),
        optional(seq(":", field("returns", $.type))),
        optional(seq("in", field("datasource", $.identifier))),
        field("body", $.block),
      ),
    trigger_event: (_) => choice("insert", "update", "delete"),
    parameters: ($) => seq("(", commaSep($.parameter), ")"),
    // A trigger's parameters are `new` and `old`, the row after and before.
    parameter: ($) => seq(field("name", $.identifier), ":", field("type", $.type)),
    // `(row) => row.qty > 0`, `(row) => { stock: row.stock - 1 }`, `(row) => { … }`,
    // `() => set(…)`: the functions the data operations take.
    lambda: ($) =>
      seq(
        "(",
        optional(field("parameter", $.identifier)),
        ")",
        "=>",
        field("body", choice($._expression, $.record, $.block)),
      ),

    block: ($) => seq("{", repeat(seq($._statement, optional(";"))), "}"),
    _statement: ($) =>
      choice(
        $.let_statement,
        $.assignment,
        $.if_statement,
        $.for_statement,
        $.return_statement,
        $.raise_statement,
        $.insert_statement,
        $.update_statement,
        $.delete_statement,
        $.set_statement,
        $.call_expression,
      ),
    let_statement: ($) =>
      seq("let", field("name", $.identifier), optional(seq(":", field("type", $.type))), "=", field("value", $._expression)),
    assignment: ($) =>
      seq(field("target", choice($.identifier, $.member_expression)), "=", field("value", $._expression)),
    if_statement: ($) =>
      prec.right(
        seq(
          "if",
          "(",
          field("condition", $._expression),
          ")",
          field("consequence", $.block),
          optional(seq("else", field("alternative", choice($.if_statement, $.block)))),
        ),
      ),
    for_statement: ($) =>
      seq(
        "for",
        "(",
        field("row", $.identifier),
        "in",
        choice(
          // `chunk 500`: a redis loop taken that many rows a call.
          seq(field("model", $.identifier), optional($.where_clause), optional($.chunk_clause)),
          field("range", $.range),
        ),
        ")",
        field("body", $.block),
      ),
    chunk_clause: ($) => seq("chunk", field("rows", $.number)),
    // `0..n`: from `from` up to, not including, `to`.
    range: ($) => seq(field("from", $._expression), "..", field("to", $._expression)),
    // A bare `return` is followed by `;` or the closing brace.
    return_statement: ($) => prec.right(seq("return", optional(field("value", $._expression)))),
    raise_statement: ($) => seq("raise", field("message", $.string)),
    insert_statement: ($) => seq("insert", field("model", $.identifier), field("values", $.record)),
    update_statement: ($) =>
      seq("update", field("model", $.identifier), "set", field("values", $.record), $.where_clause),
    delete_statement: ($) => seq("delete", field("model", $.identifier), $.where_clause),
    // In an action: the whole row of a redis model.
    set_statement: ($) => seq("set", field("model", $.identifier), field("values", $.record)),
    record: ($) => seq("{", commaSep($.record_field), optional(","), "}"),
    record_field: ($) => seq(field("name", $.identifier), ":", field("value", $._expression)),
    where_clause: ($) => seq("where", field("condition", $._expression)),

    _expression: ($) =>
      choice(
        $.binary_expression,
        $.unary_expression,
        $.member_expression,
        $.call_expression,
        $.parenthesized_expression,
        $.identifier,
        $.number,
        $.string,
        $.boolean,
        $.null,
      ),
    binary_expression: ($) => {
      const table = [
        ["||", PREC.or],
        ["&&", PREC.and],
        [choice("==", "!=", "<", "<=", ">", ">="), PREC.compare],
        [choice("+", "-"), PREC.add],
        [choice("*", "/", "%"), PREC.multiply],
      ];
      return choice(
        ...table.map(([operator, precedence]) =>
          prec.left(
            precedence,
            seq(field("left", $._expression), field("operator", operator), field("right", $._expression)),
          ),
        ),
      );
    },
    unary_expression: ($) =>
      prec(PREC.unary, seq(field("operator", choice("!", "-")), field("operand", $._expression))),
    // `new.price`, `row.id`, `OrderItem.qty`
    member_expression: ($) =>
      prec(PREC.member, seq(field("object", $.identifier), ".", field("property", $.identifier))),
    // A call, or a query such as `count(Product where stock > 0)`.
    // The data operations are calls too: `update(Order, { id: id }, { status: "paid" })`,
    // `each(rows, (row) => { … })`. Five of their names are keywords of the older forms.
    call_expression: ($) =>
      seq(
        field(
          "function",
          choice($.identifier, alias(choice("raise", "insert", "update", "delete", "set"), $.identifier)),
        ),
        "(",
        optional(seq(commaSep(choice($._expression, $.record, $.lambda)), optional($.where_clause))),
        ")",
      ),
    parenthesized_expression: ($) => seq("(", $._expression, ")"),
    null: (_) => "null",

    enum_declaration: ($) =>
      seq("enum", field("name", $.identifier), "{", repeat($.enum_value), "}"),
    enum_value: ($) => $.identifier,

    // The shape of a JSON value: fields only, no attributes.
    type_declaration: ($) =>
      seq("type", field("name", $.identifier), "{", repeat(choice($.field, $.other_keys)), "}"),
    // `[key] Text`: every key the type does not declare holds a value of this type.
    other_keys: ($) =>
      seq("[", field("name", $.identifier), "]", field("type", $.type), repeat($.attribute)),

    model_declaration: ($) =>
      seq(
        "model",
        field("name", $.identifier),
        // `model Session in cache {`: the datasource that holds it.
        optional(seq("in", field("datasource", $.identifier))),
        "{",
        repeat(choice($.field, $.model_attribute)),
        "}",
      ),

    field: ($) =>
      seq(field("name", $.identifier), field("type", $.type), repeat($.attribute)),

    type: ($) =>
      seq(
        field("name", $.identifier),
        optional($.arguments),
        repeat($.array_suffix),
        optional($.optional_suffix),
      ),
    // One token, so `[` followed by a name can start a type's `[key]` line instead.
    array_suffix: (_) => token(seq("[", /[ \t]*/, "]")),
    optional_suffix: (_) => "?",

    attribute: ($) => seq("@", field("name", $.identifier), optional($.arguments)),
    model_attribute: ($) => seq("@@", field("name", $.identifier), optional($.arguments)),

    arguments: ($) => seq("(", commaSep($.argument), ")"),
    argument: ($) =>
      seq(optional(seq(field("key", $.identifier), ":")), field("value", $._value)),
    // `Model.field` names an edge end: `@edge(Follows.followee)`.
    _value: ($) =>
      choice(
        $.string,
        $.number,
        $.boolean,
        $.call,
        $.member_expression,
        $.identifier,
        $.list,
        // `where:` and `check:` of `@@allow`.
        $.binary_expression,
        $.unary_expression,
        $.call_expression,
        $.parenthesized_expression,
      ),
    call: ($) => seq(field("function", $.identifier), "(", ")"),
    list: ($) => seq("[", commaSep($.argument), "]"),

    boolean: (_) => choice("true", "false"),
    // The only escapes are \" and \; a string does not span lines.
    string: ($) =>
      seq('"', repeat(choice($.string_content, $.escape_sequence)), token.immediate('"')),
    string_content: (_) => token.immediate(prec(1, /[^"\\\n]+/)),
    escape_sequence: (_) => token.immediate(/\\["\\]/),
    number: (_) => /-?[0-9]+(\.[0-9]+)?(e[+-]?[0-9]+)?/,
    identifier: (_) => /[A-Za-z_][A-Za-z0-9_]*/,
    comment: (_) => token(seq("//", /[^\n]*/)),
  },
});
