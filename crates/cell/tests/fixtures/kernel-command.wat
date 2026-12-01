(component
  (import "wetware:transport/connection@0.2.0" (instance
    (type $error (variant (case "failed" string)))
    (export "transport-error" (type $transport-error (eq $error)))
    (export "open" (func (param "outgoing" (stream u8))
      (result (tuple (stream u8) (future (result (error $transport-error)))))))))
  (core module $memory (memory (export "memory") 1) (data (i32.const 0) "route\0a"))
  (core instance $mem (instantiate $memory))
  (type $boot-result (result (error (record (field "code" u32) (field "message" string)))))
  (core func $init-return (canon task.return (result $boot-result) (memory $mem "memory")))
  (core func $task-return (canon task.return (result (result))))
  (core module $noop
    (import "" "task-return" (func $task-return (param i32)))
    (import "" "init-return" (func $init-return (param i32 i32 i32 i32)))
    (func (export "initialize") i32.const 0 i32.const 0 i32.const 0 i32.const 0 call $init-return)
    (func (export "run")
      i32.const 0
      call $task-return))
  (core instance $instance
    (instantiate $noop
      (with "" (instance (export "init-return" (func $init-return)) (export "task-return" (func $task-return))))))
  (type $error-record (record (field "code" u32) (field "message" string)))
  (func $initialize async (result (result (error $error-record)))
    (canon lift (core func $instance "initialize") async (memory $mem "memory")))
  (instance (export (interface "wetware:kernel-runtime/boot@2.0.0"))
    (export "boot-error" (type $error-record))
    (export "initialize" (func $initialize)))
  (func $run async (result (result))
    (canon lift (core func $instance "run") async))
  (instance (export (interface "wasi:cli/run@0.3.0"))
    (export "run" (func $run))))
