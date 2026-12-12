; Refine the bundled Python query with the roles used by Den's theme.

; The trailing property pattern in the bundled query wins on the callee.
(call function: (attribute attribute: (identifier) @function))

(keyword_argument name: (identifier) @den.python.parameter)
(parameters (identifier) @den.python.parameter)
(typed_parameter (identifier) @den.python.parameter)
(default_parameter name: (identifier) @den.python.parameter)
(typed_default_parameter name: (identifier) @den.python.parameter)

((identifier) @den.python.receiver
 (#any-of? @den.python.receiver "self" "cls"))
((call function: (identifier) @function)
 (#any-of? @function "self" "cls"))

["if" "elif" "else" "match" "case"] @den.python.conditional
["and" "or" "not" "is" "in" "is not" "not in" "del"] @keyword

["(" ")" "[" "]" "{" "}" "," "." ":" ";"] @punctuation
(decorator "@" @attribute)

; Drop the enclosing string foreground inside a replacement field.
(interpolation) @den.python.plain
(interpolation "{" @den.python.interpolation "}" @den.python.interpolation)
(type_conversion) @den.python.interpolation
