(component
  (core func $return (canon task.return (result (result))))
  (core module $command
    (import "" "return" (func $return (param i32)))
    (func (export "run")
      ;; Only lane 2 supplies the success tag.
      v128.const i32x4 1 1 0 1
      i32x4.extract_lane 2
      call $return))
  (core instance $i (instantiate $command
    (with "" (instance (export "return" (func $return))))))
  (func $run async (result (result)) (canon lift (core func $i "run") async))
  (instance (export "wasi:cli/run@0.3.0") (export "run" (func $run))))
