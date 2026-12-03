(module
  (import "glia.command.v1" "read_byte" (func $read (result i32)))
  (import "glia.command.v1" "write_byte" (func $write (param i32) (result i32)))
  (func (export "glia_main_v1") (result i32)
    (local $byte i32)
    call $read local.tee $byte
    i32.const -1 i32.eq
    if i32.const 0 return end  ;; EOF returns unit.
    local.get $byte i32.const -2 i32.eq
    if i32.const 1 return end  ;; Uncaught ReadError.
    local.get $byte call $write))  ;; 0 for unit, 1 for uncaught WriteError.
