    (func (export "write") (param $ptr i32) (param $len i32) (result i32)
      (local $pair i64) (local $writer i32) (local $future i32)
      (local $chunk i32) (local $status i32) (local $n i32)
      local.get $ptr local.get $len call $range
      local.get $len i32.eqz if i32.const 0 return end

      call $new local.tee $pair i32.wrap_i64 call $open local.set $future
      local.get $pair i64.const 32 i64.shr_u i32.wrap_i64 local.set $writer
      block $finish
        loop $more
          local.get $len i32.const 65536
          local.get $len i32.const 65536 i32.lt_u select local.set $chunk
          local.get $writer local.get $ptr local.get $chunk call $write
          local.get $writer call $complete local.tee $status
          i32.const 15 i32.and br_if $finish
          ;; Only positive COMPLETED progress authorizes sending the suffix.
          local.get $status i32.const 4 i32.shr_u local.tee $n
          i32.eqz br_if $finish
          local.get $n local.get $chunk i32.gt_u br_if $finish
          local.get $ptr local.get $n i32.add local.set $ptr
          local.get $len local.get $n i32.sub local.tee $len br_if $more
        end
      end
      local.get $len
      local.get $writer call $close
      ;; Always consume the completion. Check both the future read status
      ;; and the result discriminant at offset 1 before returning success.
      local.get $future i32.const 1 call $read
      local.get $future call $complete
      i32.or
      local.get $future call $release
      i32.const 1 i32.load8_u i32.or
      i32.const 0 i32.ne)
