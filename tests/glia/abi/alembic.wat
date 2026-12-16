(module
  (import "glia.command.v1" "write_byte"
    (func $write (param i32) (result i32)))

  (func (export "glia_main_v1") (result i32)
    ;; U+2697 ALEMBIC
    i32.const 0xE2 call $write
    if i32.const 1 return end
    i32.const 0x9A call $write
    if i32.const 1 return end
    i32.const 0x97 call $write
    if i32.const 1 return end

    ;; U+FE0F VARIATION SELECTOR-16
    i32.const 0xEF call $write
    if i32.const 1 return end
    i32.const 0xB8 call $write
    if i32.const 1 return end
    i32.const 0x8F call $write))
