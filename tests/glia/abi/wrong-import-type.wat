(module
  (import "glia.command.v2" "write" (func $send (param i32) (result i32)))
  (import "glia.data.v2" "memory" (memory 1))
  (func (export "glia_main_v2") (result i32) i32.const 0))
