(module
  (import "glia.command.v2" "write" (func $send (param i32 i32) (result i32)))
  (import "glia.data.v2" "memory" (memory 1))
  ;; UTF-8 for U+2697 ALEMBIC and U+FE0F VARIATION SELECTOR-16.
  (data (i32.const 16) "\e2\9a\97\ef\b8\8f")
  (func (export "glia_main_v2") (result i32)
    i32.const 16 i32.const 6 call $send))
