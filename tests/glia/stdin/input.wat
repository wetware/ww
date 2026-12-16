    ;; Experimental extension inside the stdout module. The tuple occupies
    ;; [0,8) only until both handles have moved into globals.
    (global $reader (mut i32) (i32.const 0))
    (global $future (mut i32) (i32.const 0))
    ;; 0 unopened, 1 active, 2 drained, 3 EOF, 4 ReadError.
    (global $state (mut i32) (i32.const 0))
    (global $opens (mut i32) (i32.const 0))
    (global $reads (mut i32) (i32.const 0))

    (global $stops (mut i32) (i32.const 0))
    (global $releases (mut i32) (i32.const 0))
    (global $completions (mut i32) (i32.const 0))
    (func $drop_input
      global.get $reader call $stop
      global.get $stops i32.const 1 i32.add global.set $stops
      global.get $future call $release
      global.get $releases i32.const 1 i32.add global.set $releases)

    (func (export "finish")
      global.get $state i32.const 1 i32.sub i32.const 2 i32.lt_u
      if
        ;; Early return must drop both handles without reading the future.
        global.get $completions if unreachable end
        call $drop_input
      else
        global.get $completions global.get $opens i32.ne if unreachable end
      end
      global.get $stops global.get $opens i32.ne if unreachable end
      global.get $releases global.get $opens i32.ne if unreachable end)

    (func $range (param $ptr i32) (param $len i32)
      local.get $ptr i32.const 16 i32.lt_u if unreachable end
      local.get $ptr i64.extend_i32_u local.get $len i64.extend_i32_u i64.add
      memory.size i64.extend_i32_u i64.const 16 i64.shl
      i64.gt_u if unreachable end)

    (func $some (param $ptr i32) (param $len i32) (result i32)
      (local $status i32) (local $n i32)
      local.get $ptr local.get $len call $range
      local.get $len i32.eqz if i32.const 0 return end
      global.get $state i32.eqz if
        global.get $opens if unreachable end
        i32.const 1 global.set $opens
        i32.const 0 call $input
        i32.const 0 i32.load global.set $reader
        i32.const 4 i32.load global.set $future
        i32.const 1 global.set $state
      end
      global.get $state i32.const 1 i32.eq if
        local.get $len i32.const 65536 i32.gt_u if i32.const 65536 local.set $len end
        global.get $reads i32.const 1 i32.add global.set $reads
        global.get $reader local.get $ptr local.get $len call $take
        global.get $reader call $complete local.tee $status
        i32.const 4 i32.shr_u local.tee $n local.get $len i32.gt_u if unreachable end
        local.get $status i32.const 15 i32.and local.tee $status
        i32.const 1 i32.gt_u if unreachable end
        ;; DROPPED may carry a final count. Defer the future until another read.
        local.get $status if i32.const 2 global.set $state end
        local.get $n if local.get $n return end
        local.get $status i32.eqz if unreachable end
      end
      global.get $state i32.const 2 i32.eq if
        global.get $completions i32.const 1 i32.add global.set $completions
        global.get $future i32.const 1 call $read
        global.get $future call $complete
        i32.const 1 i32.load8_u i32.or
        if i32.const 4 global.set $state else i32.const 3 global.set $state end
        call $drop_input
      end
      i32.const 3 global.get $state i32.sub)

    ;; Test telemetry, called only after consuming the input.
    (func (export "stats")
      i32.const 8212 global.get $opens i32.store
      i32.const 8216 global.get $reads i32.store)
