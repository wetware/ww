    ;; Identical refill code lives in either the adapter or the caller.
    ;; [16,4112) is private to the owner of the cursor.
    (global $pos (mut i32) (i32.const 0))
    (global $endpos (mut i32) (i32.const 0))
    (func $byte (result i32) (local $n i32)
      global.get $pos global.get $endpos i32.eq if
        i32.const 16 i32.const 4096 call $some local.tee $n
        i32.const 0 i32.le_s if local.get $n i32.const 1 i32.sub return end
        i32.const 16 global.set $pos
        local.get $n i32.const 16 i32.add global.set $endpos
      end
      global.get $pos i32.load8_u
      global.get $pos i32.const 1 i32.add global.set $pos)
