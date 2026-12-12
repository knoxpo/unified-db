(comment) @comment

["enum" "model" "type" "generator" "datasource" "fn" "function" "procedure" "trigger" "action" "import" "from"] @keyword

(import_declaration name: (identifier) @type)

[
  "let" "if" "else" "for" "in" "return" "raise" "insert" "update" "delete" "set" "where" "chunk"
  "before" "after" "on" "when"
] @keyword

(trigger_event) @keyword

(enum_declaration name: (identifier) @type)
(model_declaration name: (identifier) @type)
(type_declaration name: (identifier) @type)
(enum_value) @constant

(field name: (identifier) @property)
(auth_declaration model: (identifier) @type)
(auth_binding name: (identifier) @property field: (identifier) @property)
(other_keys name: (identifier) @variable.parameter)
(type name: (identifier) @type)

(attribute "@" @attribute name: (identifier) @attribute)
(model_attribute "@@" @attribute name: (identifier) @attribute)

(argument key: (identifier) @variable.parameter)
(argument value: (identifier) @constant)
(call function: (identifier) @function)

; Access
["role" "inherits" "auth" "policy" "roles" "allow" "check"] @keyword
(role_declaration name: (identifier) @type)
(role_declaration parent: (identifier) @type)
(policy_declaration name: (identifier) @function)
(policy_declaration model: (identifier) @type)
(policy_setting role: (identifier) @type)
(policy_setting operation: (identifier) @constant)
((member_expression object: (identifier) @variable.builtin)
  (#eq? @variable.builtin "auth"))

; Generators
(generator_declaration name: (identifier) @type)
(generator_setting key: (identifier) @property)
(datasource_declaration name: (identifier) @type)
(model_declaration datasource: (identifier) @type)
(datasource_setting key: (identifier) @property)

; Routines
(fn_declaration name: (identifier) @function)
(routine_attribute "@" @attribute name: (identifier) @attribute)
(routine_argument key: (identifier) @variable.parameter)
(routine_argument value: (identifier) @type)
(lambda parameter: (identifier) @variable.parameter)
"=>" @operator
(function_declaration name: (identifier) @function)
(procedure_declaration name: (identifier) @function)
(action_declaration name: (identifier) @function)
(trigger_declaration name: (identifier) @function)
(trigger_declaration model: (identifier) @type)
(parameter name: (identifier) @variable.parameter)
(let_statement name: (identifier) @variable)
(for_statement row: (identifier) @variable)
(for_statement model: (identifier) @type)
(insert_statement model: (identifier) @type)
(update_statement model: (identifier) @type)
(delete_statement model: (identifier) @type)
(record_field name: (identifier) @property)
(member_expression property: (identifier) @property)
((member_expression object: (identifier) @variable.builtin)
  (#any-of? @variable.builtin "new" "old"))
((member_expression object: (identifier) @type)
  (#match? @type "^[A-Z]"))
(call_expression function: (identifier) @function)
((call_expression function: (identifier) @function.builtin)
  (#any-of? @function.builtin
    "now" "coalesce" "length" "lower" "upper" "abs" "round" "concat"
    "substring" "padStart" "toHex" "hex" "byteAt" "randomBytes" "epochSeconds"
    "count" "exists" "sum" "min" "max" "avg" "one"
    "findOne" "findMany" "insert" "update" "delete" "set" "each" "batch" "chunk" "afterCommit" "raise"))
; A model named as an argument: `findOne(Order, …)`.
((call_expression "(" (identifier) @type)
  (#match? @type "^[A-Z]"))
(null) @constant.builtin

(binary_expression operator: _ @operator)
(unary_expression operator: _ @operator)
"=" @operator

(string) @string
(escape_sequence) @string.escape
(number) @number
(boolean) @boolean

["{" "}" "(" ")" "[" "]"] @punctuation.bracket
["," ":" ";" "."] @punctuation.delimiter
(optional_suffix) @punctuation.special
