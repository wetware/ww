(module
  (import "glia.data.v2" "memory" (memory 1))
  (import "glia.command.v2" "read" (func $read (param i32 i32) (result i32)))
  (import "glia.command.v2" "write" (func $write (param i32 i32) (result i32)))
  (func (export "glia_main_v2") (result i32)
    (local $n i32)
    i32.const 16 i32.const 1 call $read local.tee $n
    i32.eqz if i32.const 0 return end  ;; EOF returns unit.
    local.get $n i32.const -1 i32.eq
    if i32.const 1 return end  ;; Uncaught ReadError.
    i32.const 16 i32.const 1 call $write))  ;; Unit or uncaught WriteError.
