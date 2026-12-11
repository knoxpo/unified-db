(model_declaration "model" @context name: (identifier) @name) @item
(enum_declaration "enum" @context name: (identifier) @name) @item
(type_declaration "type" @context name: (identifier) @name) @item
(field name: (identifier) @name) @item
(enum_value) @name @item
(fn_declaration
  attribute: (routine_attribute "@" @context name: (identifier) @context)?
  "fn" @context
  name: (identifier) @name) @item
(function_declaration "function" @context name: (identifier) @name) @item
(procedure_declaration "procedure" @context name: (identifier) @name) @item
(trigger_declaration "trigger" @context name: (identifier) @name) @item
(action_declaration "action" @context name: (identifier) @name) @item
(generator_declaration "generator" @context name: (identifier) @name) @item
(datasource_declaration "datasource" @context name: (identifier) @name) @item
