(module
  (import "glia.command.v2" "write" (func $write (param i32 i32) (result i32)))
  (import "glia.data.v2" "memory" (memory 1))
  (func (export "glia_main_v2") (result i32)
    (local $product i32)
    i32.const 6
    i32.const 7
    i32.mul
    local.set $product

    ;; Encode a two-digit product immediately after adapter scratch.
    i32.const 16
    local.get $product i32.const 10 i32.div_u
    i32.const 0x30 i32.add i32.store8
    i32.const 17
    local.get $product i32.const 10 i32.rem_u
    i32.const 0x30 i32.add i32.store8

    ;; Propagate the write result as the command completion tag.
    i32.const 16 i32.const 2 call $write))
