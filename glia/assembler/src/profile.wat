;; Type witnesses for the interfaces in doc/glia/core-abi.md.
;; The host supplies the first three. The command supplies run.
(component
  (import "wasi:cli/types@0.3.0" (instance $types
    (type $error (enum "io" "illegal-byte-sequence" "pipe"))
    (export "error-code" (type (eq $error)))))
  (alias export $types "error-code" (type $error))
  (import "wasi:cli/stdin@0.3.0" (instance
    (export "error-code" (type $err (eq $error)))
    (export "read-via-stream" (func
      (result (tuple (stream u8) (future (result (error $err)))))))))
  (import "wasi:cli/stdout@0.3.0" (instance
    (export "error-code" (type $err (eq $error)))
    (export "write-via-stream" (func
      (param "data" (stream u8)) (result (future (result (error $err))))))))
  (import "wasi:cli/run@0.3.0" (instance
    (export "run" (func async (result (result)))))))
