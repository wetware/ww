;; Write one byte to stdout only after the clock returns a live timer subtask.
(component
  (import "wasi:clocks/monotonic-clock@0.3.0" (instance $clock
    (export "wait-for" (func async (param "how-long" u64)))))
  (type $errors (instance (type $e (enum "io" "illegal-byte-sequence" "pipe"))
    (export "error-code" (type (eq $e)))))
  (import "wasi:cli/types@0.3.0" (instance $types (type $errors)))
  (alias export $types "error-code" (type $error))
  (type $bytes (stream u8))
  (type $flushed (future (result (error $error))))
  (import "wasi:cli/stdout@0.3.0" (instance $stdout
    (export "write-via-stream" (func (param "data" $bytes) (result $flushed)))))
  (core module $mem (memory (export "memory") 1))
  (core instance $mem (instantiate $mem))
  (alias core export $mem "memory" (core memory $memory))
  (core func $start (canon lower (func $clock "wait-for") async))
  (core func $stdout (canon lower (func $stdout "write-via-stream")))
  (core func $new (canon stream.new $bytes))
  (core func $write (canon stream.write $bytes async (memory $memory)))
  (core func $set (canon waitable-set.new))
  (core func $join (canon waitable.join))
  (core func $wait (canon waitable-set.wait (memory $memory)))
  (core func $done (canon task.return (result (result))))
  (core module $guest
    (import "" "memory" (memory 1))
    (import "" "start" (func $start (param i64) (result i32)))
    (import "" "stdout" (func $stdout (param i32) (result i32)))
    (import "" "new" (func $new (result i64)))
    (import "" "write" (func $write (param i32 i32 i32) (result i32)))
    (import "" "set" (func $set (result i32)))
    (import "" "join" (func $join (param i32 i32)))
    (import "" "wait" (func $wait (param i32 i32) (result i32)))
    (import "" "done" (func $done (param i32)))
    (data (i32.const 16) "T")
    (func (export "run") (local $timer i32) (local $stream i64) (local $ws i32)
      i64.const 60000000000 call $start local.tee $timer
      i32.const 15 i32.and i32.const 1 i32.ne if unreachable end ;; Started
      call $new local.tee $stream i32.wrap_i64 call $stdout drop
      local.get $stream i64.const 32 i64.shr_u i32.wrap_i64
      i32.const 16 i32.const 1 call $write drop
      local.get $timer i32.const 4 i32.shr_u call $set local.tee $ws call $join
      ;; Only this timer belongs to the set. Require its SUBTASK/Returned event.
      local.get $ws i32.const 0 call $wait i32.const 1 i32.ne if unreachable end
      i32.const 0 i32.load local.get $timer i32.const 4 i32.shr_u i32.ne if unreachable end
      i32.const 4 i32.load i32.const 2 i32.ne if unreachable end
      i32.const 0 call $done))
  (core instance $guest (instantiate $guest (with "" (instance
    (export "memory" (memory $memory)) (export "start" (func $start))
    (export "stdout" (func $stdout)) (export "new" (func $new))
    (export "write" (func $write))
    (export "set" (func $set)) (export "join" (func $join))
    (export "wait" (func $wait)) (export "done" (func $done))))))
  (func $run async (result (result)) (canon lift (core func $guest "run") async))
  (instance (export (interface "wasi:cli/run@0.3.0")) (export "run" (func $run))))
