/// Tree-sitter grammar for Unified DB schema files (`.udb`).
/// Mirrors the tokenizer and parser in crates/db-schema/src/parse.rs, which is the
/// authority. Which attributes, arguments and types are valid is checked there, not here.

const commaSep = (rule) => optional(seq(rule, repeat(seq(",", rule))));

export default grammar({
  name: "udb",

  word: ($) => $.identifier,
  extras: ($) => [/\s/, $.comment],

  rules: {
    source_file: ($) => repeat(choice($.enum_declaration, $.type_declaration, $.model_declaration)),

    enum_declaration: ($) =>
      seq("enum", field("name", $.identifier), "{", repeat($.enum_value), "}"),
    enum_value: ($) => $.identifier,

    // The shape of a JSON value: fields only, no attributes.
    type_declaration: ($) =>
      seq("type", field("name", $.identifier), "{", repeat($.field), "}"),

    model_declaration: ($) =>
      seq(
        "model",
        field("name", $.identifier),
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
    array_suffix: (_) => seq("[", "]"),
    optional_suffix: (_) => "?",

    attribute: ($) => seq("@", field("name", $.identifier), optional($.arguments)),
    model_attribute: ($) => seq("@@", field("name", $.identifier), optional($.arguments)),

    arguments: ($) => seq("(", commaSep($.argument), ")"),
    argument: ($) =>
      seq(optional(seq(field("key", $.identifier), ":")), field("value", $._value)),
    _value: ($) => choice($.string, $.number, $.boolean, $.call, $.identifier, $.list),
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
