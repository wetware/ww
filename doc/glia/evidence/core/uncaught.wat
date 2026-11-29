(module
  ;; adjusted : (Directory, i32) -> i32 !rpc+suspend+reject
  ;; main : (i32) -> i32 !rpc+suspend+reject
  (global $pc (mut i32) (i32.const 0))
  (global $adjustment (mut i32) (i32.const 0))
  (func $pack (param $op i64) (param $payload i32) (result i64)
    (i64.or (i64.shl (local.get $op) (i64.const 32)) (i64.extend_i32_u (local.get $payload))))
  (func (export "begin") (param $argument i32) (result i64)
    (if (global.get $pc) (then unreachable))
    (global.set $adjustment (local.get $argument))
    (global.set $pc (i32.const 1))
    (call $pack (i64.const 1) (i32.const 0)))
  (func (export "advance") (param $tag i32) (param $value i32) (result i64)
    (if (i32.eq (global.get $pc) (i32.const 1)) (then
      (if (local.get $tag) (then unreachable))
      (global.set $pc (i32.const 2))
      (return (call $pack (i64.const 2) (local.get $value)))))
    (if (i32.eq (global.get $pc) (i32.const 2)) (then
      (if (local.get $tag) (then unreachable))
      (global.set $pc (i32.const 3))
      (return (call $pack (i64.const 3) (local.get $value)))))
    (if (i32.ne (global.get $pc) (i32.const 3)) (then unreachable))
    (if (i32.gt_u (local.get $tag) (i32.const 1)) (then unreachable))
    (global.set $pc (i32.const 4))
    (if (result i64) (local.get $tag)
      (then (call $pack (i64.const 5) (local.get $value)))
      (else (call $pack (i64.const 4) (i32.add (local.get $value) (global.get $adjustment)))))))
