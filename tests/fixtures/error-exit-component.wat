;; A command whose run returns an error result, so the process wait reports a
;; non-zero exit status. Identical to counted-start-component.wat except the
;; run result on the export. It qualifies exit-status propagation through a
;; user-bound Runtime without a guest exit API, which the Glia and WASI command
;; surfaces do not expose to ordinary programs.
(component
  (core func $task-return (canon task.return (result (result))))
  (core module $command
    (import "" "task-return" (func $task-return (param i32)))
    (func $start
      (local $remaining i32)
      i32.const 3000
      local.set $remaining
      (loop $spin
        local.get $remaining
        i32.const 1
        i32.sub
        local.tee $remaining
        br_if $spin))
    (start $start)
    (func (export "run")
      i32.const 1
      call $task-return))
  (core instance $instance
    (instantiate $command
      (with "" (instance
        (export "task-return" (func $task-return))))))
  (func $run async (result (result))
    (canon lift (core func $instance "run") async))
  (instance (export (interface "wasi:cli/run@0.3.0"))
    (export "run" (func $run))))