(comment) @comment

["enum" "model" "type"] @keyword

(enum_declaration name: (identifier) @type)
(model_declaration name: (identifier) @type)
(type_declaration name: (identifier) @type)
(enum_value) @constant

(field name: (identifier) @property)
(type name: (identifier) @type)

(attribute "@" @attribute name: (identifier) @attribute)
(model_attribute "@@" @attribute name: (identifier) @attribute)

(argument key: (identifier) @variable.parameter)
(argument value: (identifier) @constant)
(call function: (identifier) @function)

(string) @string
(escape_sequence) @string.escape
(number) @number
(boolean) @boolean

["{" "}" "(" ")" "[" "]"] @punctuation.bracket
["," ":"] @punctuation.delimiter
(optional_suffix) @punctuation.special
