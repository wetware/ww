(component
  (import "wasi:cli/types@0.3.0" (instance $types
    (type $error (enum "io" "illegal-byte-sequence" "pipe"))
    (export "error-code" (type (eq $error)))))
  (alias export $types "error-code" (type $error))
  (import "wasi:cli/stdout@0.3.0" (instance $stdout
    (export "error-code" (type $err (eq $error)))
    (export "write-via-stream" (func
      (param "data" (stream u8)) (result (future (result (error $err))))))))
  (type $bytes (stream u8))
  (type $completion (future (result (error $error))))
  (core module $buffer (memory (export "memory") 1))
  (core instance $buf (instantiate $buffer))
  (alias core export $buf "memory" (core memory $mem))
  (core func $new (canon stream.new $bytes))
  (core func $open (canon lower (func $stdout "write-via-stream")))
  (core func $write (canon stream.write $bytes async (memory $mem)))
  (core func $close (canon stream.drop-writable $bytes))
  (core func $read (canon future.read $completion async (memory $mem)))
  (core func $release (canon future.drop-readable $completion))

  (core func $set (canon waitable-set.new))
  (core func $join (canon waitable.join))
  (core func $wait (canon waitable-set.wait (memory $mem)))
  (core func $end (canon waitable-set.drop))

  (core module $output
    (import "io" "memory" (memory 1))
    (import "io" "new" (func $new (result i64)))
    (import "io" "open" (func $open (param i32) (result i32)))
    (import "io" "write" (func $write (param i32 i32 i32) (result i32)))
    (import "io" "close" (func $close (param i32)))
    (import "io" "read" (func $read (param i32 i32) (result i32)))
    (import "io" "release" (func $release (param i32)))
    (import "io" "set" (func $set (result i32)))
    (import "io" "join" (func $join (param i32 i32)))
    (import "io" "wait" (func $wait (param i32 i32) (result i32)))
    (import "io" "end" (func $end (param i32)))
    ;; For BLOCKED, the second event payload word holds the transfer result.
    (func $complete (export "complete") (param $status i32) (param $handle i32) (result i32) (local $s i32)
      local.get $status i32.const -1 i32.ne if local.get $status return end
      local.get $handle call $set local.tee $s call $join
      local.get $s i32.const 20 call $wait drop
      local.get $handle i32.const 0 call $join
      local.get $s call $end
      i32.const 24 i32.load)
    (global $failed (export "failed") (mut i32) (i32.const 0))
    (func (export "print") (param $value i32)
      (local $n i32) (local $pos i32) (local $handles i64)
      (local $writer i32) (local $future i32) (local $transfer i32)
      global.get $failed if return end
      ;; Format digits backwards into [0,16). Unsigned division also handles INT_MIN.
      i32.const 16 local.set $pos
      local.get $value i32.const 0 i32.lt_s
      if (result i32) i32.const 0 local.get $value i32.sub else local.get $value end
      local.set $n
      loop $digit
        local.get $pos i32.const 1 i32.sub local.tee $pos
        local.get $n i32.const 10 i32.rem_u i32.const 48 i32.add i32.store8
        local.get $n i32.const 10 i32.div_u local.tee $n br_if $digit
      end
      local.get $value i32.const 0 i32.lt_s
      if local.get $pos i32.const 1 i32.sub local.tee $pos i32.const 45 i32.store8 end
      call $new local.tee $handles i32.wrap_i64 call $open local.set $future
      local.get $handles i64.const 32 i64.shr_u i32.wrap_i64 local.set $writer
      block $closed
        loop $send
          local.get $writer local.get $pos i32.const 16 local.get $pos i32.sub call $write
          local.get $writer call $complete
          local.tee $transfer i32.const 15 i32.and
          if i32.const 1 global.set $failed br $closed end
          local.get $transfer i32.const 4 i32.shr_u local.get $pos i32.add local.tee $pos
          i32.const 16 i32.lt_u br_if $send
        end
      end
      local.get $writer call $close
      ;; Wait for the host's completion future and test the result discriminant at 16.
      local.get $future i32.const 16 call $read
      local.get $future call $complete
      i32.const 16 i32.load8_u i32.or
      if i32.const 1 global.set $failed end
      local.get $future call $release))
  (core instance $io (instantiate $output (with "io" (instance
    (export "memory" (memory $mem))
    (export "set" (func $set)) (export "join" (func $join))
    (export "wait" (func $wait)) (export "end" (func $end))
    (export "new" (func $new)) (export "open" (func $open))
    (export "write" (func $write)) (export "close" (func $close))
    (export "read" (func $read)) (export "release" (func $release))))))

  (core module $program
  ;; map : ((t0) -> t1 !e13, Pair<t0>) -> Pair<t1> !e13
  ;; product : (Pair<i32>) -> i32 !pure
  ;; tap : (i32) -> i32 !output
  ;; main : (i32) -> i32 !output
  (import "glia" "print" (func $print (param i32)))
  (func (export "main") (param i32) (result i32)
    (local i32 i32 i32 i32 i32 i32 i32)
    (local.set 1 (i32.const 1))
    (local.set 2 (i32.add (local.get 0) (local.get 1)))
    (local.set 3 (i32.const 4))
    (local.set 4 (i32.add (local.get 0) (local.get 3)))
    (call $print (local.get 4))
    (local.set 5 (i32.const 4))
    (local.set 6 (i32.add (local.get 2) (local.get 5)))
    (call $print (local.get 6))
    (local.set 7 (i32.mul (local.get 4) (local.get 6)))
    (local.get 7)))
  (core instance $user (instantiate $program (with "glia" (instance
    (export "print" (func $io "print"))))))
  (import "wasi:cli/stdin@0.3.0" (instance $stdin
    (export "error-code" (type $err (eq $error)))
    (export "read-via-stream" (func
      (result (tuple (stream u8) (future (result (error $err)))))))))
  (core func $input (canon lower (func $stdin "read-via-stream") (memory $mem)))
  (core func $take (canon stream.read $bytes async (memory $mem)))
  (core func $stop (canon stream.drop-readable $bytes))
  (core module $digit
    (import "" "memory" (memory 1))
    (import "" "input" (func $input (param i32)))
    (import "" "take" (func $take (param i32 i32 i32) (result i32)))
    (import "" "stop" (func $stop (param i32)))
    (import "" "complete" (func $complete (param i32 i32) (result i32)))
    (import "" "read" (func $read (param i32 i32) (result i32)))
    (import "" "release" (func $release (param i32)))
    (import "" "failed" (global $failed (mut i32)))
    (import "" "main" (func $main (param i32) (result i32)))
    (func (export "main") (result i32)
      (local $reader i32) (local $future i32) (local $count i32) (local $digit i32)
      ;; The lowered tuple puts the stream and future handles at 32 and 36.
      i32.const 32 call $input
      i32.const 32 i32.load local.tee $reader
      i32.const 40 i32.const 1 call $take
      local.get $reader call $complete i32.const 4 i32.shr_u local.set $count
      local.get $reader call $stop
      i32.const 36 i32.load local.tee $future i32.const 44 call $read
      local.get $future call $complete i32.const 44 i32.load8_u i32.or
      local.get $future call $release
      local.get $count i32.const 1 i32.ne i32.or
      i32.const 40 i32.load8_u i32.const 48 i32.sub local.tee $digit i32.const 9 i32.gt_u i32.or
      if i32.const 1 global.set $failed i32.const 0 return end
      local.get $digit call $main))
  (core instance $entry (instantiate $digit (with "" (instance
    (export "memory" (memory $mem))
    (export "input" (func $input)) (export "take" (func $take))
    (export "stop" (func $stop)) (export "complete" (func $io "complete"))
    (export "read" (func $read)) (export "release" (func $release))
    (export "failed" (global $io "failed")) (export "main" (func $user "main"))))))

  (core func $done (canon task.return (result (result))))
  (core module $command
    (import "" "main" (func $main (result i32)))
    (import "" "print" (func $print (param i32)))
    (import "" "failed" (global $failed (mut i32)))
    (import "" "done" (func $done (param i32)))
    (func (export "run") call $main call $print global.get $failed call $done))
  (core instance $app (instantiate $command (with "" (instance
    (export "main" (func $entry "main")) (export "print" (func $io "print"))
    (export "failed" (global $io "failed")) (export "done" (func $done))))))
  (func $run async (result (result)) (canon lift (core func $app "run") async))
  (instance (export (interface "wasi:cli/run@0.3.0")) (export "run" (func $run))))
