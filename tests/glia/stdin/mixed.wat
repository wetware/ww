    (func (export "read") (param $ptr i32) (param $len i32) (result i32)
      (local $left i32)
      local.get $ptr local.get $len call $range
      local.get $ptr i32.const 4112 i32.lt_u if unreachable end
      global.get $endpos global.get $pos i32.sub local.tee $left
      i32.eqz if local.get $ptr local.get $len call $some return end
      local.get $left local.get $len i32.lt_u if local.get $left local.set $len end
      local.get $ptr global.get $pos local.get $len memory.copy
      global.get $pos local.get $len i32.add global.set $pos
      local.get $len)
