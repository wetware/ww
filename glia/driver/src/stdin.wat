    ;; Move the tuple out of shared scratch before waiting or writing.
    (global $reader (mut i32) (i32.const 0))
    (global $future (mut i32) (i32.const 0))
    ;; 0 unopened, 1 active, 2 drained (completion pending), 3 EOF, 4 ReadError.
    (global $state (mut i32) (i32.const 0))

    (func $drop_input
      global.get $reader call $stop
      global.get $future call $release)

    (func (export "finish")
      ;; Early return discards input without waiting for completion.
      global.get $state i32.const 1 i32.eq
      global.get $state i32.const 2 i32.eq i32.or
      if call $drop_input end)

    (func (export "read") (param $ptr i32) (param $len i32) (result i32)
      (local $status i32) (local $n i32)
      local.get $ptr local.get $len call $range
      local.get $len i32.eqz if i32.const 0 return end
      global.get $state i32.eqz if
        i32.const 0 call $input
        i32.const 0 i32.load global.set $reader
        i32.const 4 i32.load global.set $future
        i32.const 1 global.set $state
      end
      global.get $state i32.const 1 i32.eq if
        local.get $len i32.const 65536 i32.gt_u if i32.const 65536 local.set $len end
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
        global.get $future i32.const 1 call $read
        global.get $future call $complete
        i32.const 1 i32.load8_u i32.or
        if i32.const 4 global.set $state else i32.const 3 global.set $state end
        call $drop_input
      end
      i32.const 3 global.get $state i32.sub)
