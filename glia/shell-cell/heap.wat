;; Private to one shell component. A handle combines an allocation serial
;; and a table index. No reference or linear memory crosses the interface.
;;
;; Scalar roots keep the original put/alias/read/release protocol. Composite
;; roots are immutable after record_seal; builders live only in a reserved
;; root, so abandoning a root releases the unpublished graph. Tag words are
;; opaque compiler-supplied identity bits and are never interpreted here.
;;
;; $allocated_* counters observe cumulative construction work. $retained_*
;; counters charge each reachable node and field array exactly once while its
;; reference count is non-zero (including provisional builders); releasing
;; the last retaining reference drains the charge through an embedded
;; worklist without host recursion. Unit is a shared singleton and is not
;; charged. The roots table bounds live roots; helper admission does not
;; reject on cumulative allocation totals.
(module
  (rec
    (type $fields (array (mut (ref null $value))))
    (type $value (struct
      ;; 0 reserved/empty, 1 scalar, 2 sealed record/tuple, 3 unit,
      ;; 4 record/tuple under construction. Other values are invalid.
      (field $kind (mut i32))
      (field $refs (mut i64))
      (field $next (mut (ref null $value)))
      ;; Raw scalar bits are preserved without normalization. Numeric kind
      ;; codes 1=u8, 2=i32, 3=u32, 4=i64, 5=u64, 6=f32, 7=f64;
      ;; validity is independent of kind and payload.
      (field $scalar (mut i64))
      (field $numeric_kind (mut i32))
      (field $valid (mut i32))
      (field $tag0 (mut i64))
      (field $tag1 (mut i64))
      (field $tag2 (mut i64))
      (field $children (mut (ref null $fields))))))
  (type $slot (struct
    (field $token (mut i64))
    (field $next (mut i32))
    (field $data (mut (ref null $value)))))
  (table $roots 4096 4096 (ref null $slot))
  (global $used (mut i32) (i32.const 0))
  (global $free (mut i32) (i32.const -1))
  (global $serial (mut i64) (i64.const 0))
  (global $live (mut i32) (i32.const 0))
  (global $work (mut (ref null $value)) (ref.null $value))
  ;; Cumulative construction accounting (work/resource observations only).
  (global $allocated_nodes (mut i64) (i64.const 0))
  (global $allocated_fields (mut i64) (i64.const 0))
  (global $allocated_arrays (mut i64) (i64.const 0))
  ;; Retained accounting: each reachable value/field array counted once.
  (global $retained_nodes (mut i64) (i64.const 0))
  (global $retained_fields (mut i64) (i64.const 0))
  (global $retained_arrays (mut i64) (i64.const 0))
  (global $retained_limit (mut i64) (i64.const 8388608))
  (global $unit (ref $value)
    (struct.new $value
      (i32.const 3)
      (i64.const 0)
      (ref.null $value)
      (i64.const 0)
      (i32.const 0)
      (i32.const 0)
      (i64.const 0)
      (i64.const 0)
      (i64.const 0)
      (ref.null $fields)))

  (func $get (param $h i64) (result (ref null $slot))
    (local $i i32) (local $s (ref null $slot))
    (local.set $i (i32.wrap_i64 (local.get $h)))
    (if (i32.or (i64.eqz (local.get $h)) (i32.ge_u (local.get $i) (global.get $used)))
      (then (return (ref.null $slot))))
    (local.set $s (table.get $roots (local.get $i)))
    (if (i64.ne (local.get $h) (struct.get $slot $token (local.get $s)))
      (then (return (ref.null $slot))))
    (local.get $s))

  (func $data (param $h i64) (result (ref null $value))
    (local $s (ref null $slot))
    (local.set $s (call $get (local.get $h)))
    (if (ref.is_null (local.get $s)) (then (return (ref.null $value))))
    (struct.get $slot $data (local.get $s)))

  (func $retained_bytes (result i64)
    (i64.add
      (i64.add
        (i64.mul (global.get $retained_nodes) (i64.const 64))
        (i64.mul (global.get $retained_fields) (i64.const 8)))
      (i64.mul (global.get $retained_arrays) (i64.const 16))))

  (func $kind (param $v (ref null $value)) (result i32)
    (if (ref.is_null (local.get $v)) (then (return (i32.const -1))))
    (struct.get $value $kind (local.get $v)))

  (func $empty (param $v (ref null $value)) (result i32)
    (i32.eq (call $kind (local.get $v)) (i32.const 0)))

  (func $initialized (param $v (ref null $value)) (result i32)
    (local $k i32)
    (local.set $k (call $kind (local.get $v)))
    (i32.and
      (i32.ge_s (local.get $k) (i32.const 1))
      (i32.le_s (local.get $k) (i32.const 3))))

  (func $building (param $v (ref null $value)) (result i32)
    (i32.eq (call $kind (local.get $v)) (i32.const 4)))

  (func $sealed (param $v (ref null $value)) (result i32)
    (i32.eq (call $kind (local.get $v)) (i32.const 2)))

  (func $inc (param $v (ref null $value))
    (local $k i32)
    (if (ref.is_null (local.get $v)) (then (return)))
    (local.set $k (call $kind (local.get $v)))
    (if (i32.eqz (call $initialized (local.get $v))) (then (return)))
    (if (i32.eq (local.get $k) (i32.const 3)) (then (return)))
    (struct.set $value $refs (local.get $v)
      (i64.add (struct.get $value $refs (local.get $v)) (i64.const 1))))

  (func $unref (param $v (ref null $value))
    (local $k i32) (local $refs i64)
    (if (ref.is_null (local.get $v)) (then (return)))
    (local.set $k (call $kind (local.get $v)))
    (if (i32.lt_s (local.get $k) (i32.const 0)) (then (return)))
    ;; Unit is a permanent shared singleton.
    (if (i32.eq (local.get $k) (i32.const 3)) (then (return)))
    (local.set $refs
      (i64.sub (struct.get $value $refs (local.get $v)) (i64.const 1)))
    (struct.set $value $refs (local.get $v) (local.get $refs))
    (if (i64.eqz (local.get $refs))
      (then
        (struct.set $value $next (local.get $v) (global.get $work))
        (global.set $work (local.get $v)))))

  (func $release_work
    (local $v (ref null $value)) (local $k i32)
    (local $cells (ref null $fields)) (local $i i32) (local $len i32)
    (local $child (ref null $value))
    (block $done
      (loop $drain
        (local.set $v (global.get $work))
        (br_if $done (ref.is_null (local.get $v)))
        (global.set $work (struct.get $value $next (local.get $v)))
        (struct.set $value $next (local.get $v) (ref.null $value))
        (global.set $retained_nodes
          (i64.sub (global.get $retained_nodes) (i64.const 1)))
        (local.set $k (struct.get $value $kind (local.get $v)))
        (if (i32.or
              (i32.eq (local.get $k) (i32.const 2))
              (i32.eq (local.get $k) (i32.const 4)))
          (then
            (local.set $cells (struct.get $value $children (local.get $v)))
            (if (ref.is_null (local.get $cells))
              (then (nop))
              (else
                (global.set $retained_arrays
                  (i64.sub (global.get $retained_arrays) (i64.const 1)))
                (local.set $len (array.len (local.get $cells)))
                (global.set $retained_fields
                  (i64.sub (global.get $retained_fields)
                    (i64.extend_i32_u (local.get $len))))
                (local.set $i (i32.const 0))
                (block $cells_done
                  (loop $cells_next
                    (br_if $cells_done
                      (i32.ge_u (local.get $i) (local.get $len)))
                    (local.set $child
                      (array.get $fields (local.get $cells) (local.get $i)))
                    (if (ref.is_null (local.get $child))
                      (then (nop))
                      (else
                        (array.set $fields (local.get $cells) (local.get $i)
                          (ref.null $value))
                        (call $unref (local.get $child))))
                    (local.set $i (i32.add (local.get $i) (i32.const 1)))
                    (br $cells_next)))
                (struct.set $value $children (local.get $v)
                  (ref.null $fields))))))
        (br $drain))))

  (func $drop (param $v (ref null $value))
    (call $unref (local.get $v))
    (call $release_work))

  (func (export "reserve") (result i64)
    (local $i i32) (local $s (ref null $slot)) (local $v (ref null $value))
    ;; Refuse exhaustion instead of wrapping a generation or passing the
    ;; live value-graph budget before allocating a slot or node.
    (if (i64.eq (global.get $serial) (i64.const 0xffffffff))
      (then (return (i64.const 0))))
    (if (i64.gt_u
          (i64.add (call $retained_bytes) (i64.const 64))
          (global.get $retained_limit))
      (then (return (i64.const 0))))
    (if (i32.eq (global.get $free) (i32.const -1))
      (then
        (local.set $i (global.get $used))
        (if (i32.eq (local.get $i) (table.size $roots))
          (then (return (i64.const 0))))
        (local.set $s (struct.new_default $slot))
        (table.set $roots (local.get $i) (local.get $s))
        (global.set $used (i32.add (local.get $i) (i32.const 1))))
      (else
        (local.set $i (global.get $free))
        (local.set $s (table.get $roots (local.get $i)))
        (global.set $free (struct.get $slot $next (local.get $s)))))
    ;; Allocate before the checker commits. Initialization never allocates.
    (local.set $v
      (struct.new $value
        (i32.const 0)
        (i64.const 1)
        (ref.null $value)
        (i64.const 0)
        (i32.const 0)
        (i32.const 0)
        (i64.const 0)
        (i64.const 0)
        (i64.const 0)
        (ref.null $fields)))
    (struct.set $slot $data (local.get $s) (local.get $v))
    (global.set $allocated_nodes (i64.add (global.get $allocated_nodes) (i64.const 1)))
    (global.set $retained_nodes (i64.add (global.get $retained_nodes) (i64.const 1)))
    (global.set $live (i32.add (global.get $live) (i32.const 1)))
    (global.set $serial (i64.add (global.get $serial) (i64.const 1)))
    (struct.set $slot $token (local.get $s)
      (i64.or (i64.shl (global.get $serial) (i64.const 32)) (i64.extend_i32_u (local.get $i))))
    (struct.get $slot $token (local.get $s)))

  (func (export "put") (param $h i64) (param $n i32) (result i32)
    (local $v (ref null $value))
    (local.set $v (call $data (local.get $h)))
    (if (i32.eqz (call $empty (local.get $v))) (then (return (i32.const 0))))
    (struct.set $value $kind (local.get $v) (i32.const 1))
    (struct.set $value $scalar (local.get $v) (i64.extend_i32_u (local.get $n)))
    (struct.set $value $numeric_kind (local.get $v) (i32.const 2))
    (struct.set $value $valid (local.get $v) (i32.const 1))
    (i32.const 1))

  ;; Store raw u64 bits with independent logical numeric kind and validity.
  ;; The helper preserves all bits; the consumer validates expected kind and
  ;; logical width when decoding.
  (func (export "put_numeric")
    (param $h i64) (param $kind i32) (param $bits i64) (param $valid i32)
    (result i32)
    (local $v (ref null $value))
    (local.set $v (call $data (local.get $h)))
    (if (i32.eqz (call $empty (local.get $v))) (then (return (i32.const 0))))
    (if (i32.lt_u (local.get $kind) (i32.const 1)) (then (return (i32.const 0))))
    (if (i32.gt_u (local.get $kind) (i32.const 7)) (then (return (i32.const 0))))
    (if (i32.gt_u (local.get $valid) (i32.const 1)) (then (return (i32.const 0))))
    (struct.set $value $kind (local.get $v) (i32.const 1))
    (struct.set $value $scalar (local.get $v) (local.get $bits))
    (struct.set $value $numeric_kind (local.get $v) (local.get $kind))
    (struct.set $value $valid (local.get $v) (local.get $valid))
    (i32.const 1))

  (func (export "alias") (param $dest i64) (param $src i64) (result i32)
    (local $ds (ref null $slot)) (local $ss (ref null $slot))
    (local $dv (ref null $value)) (local $sv (ref null $value))
    (local.set $ds (call $get (local.get $dest)))
    (local.set $ss (call $get (local.get $src)))
    (if (i32.or (ref.is_null (local.get $ds)) (ref.is_null (local.get $ss)))
      (then (return (i32.const 0))))
    (local.set $dv (struct.get $slot $data (local.get $ds)))
    (local.set $sv (struct.get $slot $data (local.get $ss)))
    (if (i32.eqz (call $empty (local.get $dv))) (then (return (i32.const 0))))
    (if (i32.eqz (call $initialized (local.get $sv))) (then (return (i32.const 0))))
    (call $inc (local.get $sv))
    (struct.set $slot $data (local.get $ds) (local.get $sv))
    (call $drop (local.get $dv))
    (i32.const 1))

  (func (export "read") (param $h i64) (result i64)
    (local $v (ref null $value))
    (local.set $v (call $data (local.get $h)))
    (if (i32.ne (call $kind (local.get $v)) (i32.const 1))
      (then (return (i64.const -1))))
    (if (i32.ne (struct.get $value $numeric_kind (local.get $v)) (i32.const 2))
      (then (return (i64.const -1))))
    (if (i32.eqz (struct.get $value $valid (local.get $v)))
      (then (return (i64.const -1))))
    (if (i64.gt_u (struct.get $value $scalar (local.get $v)) (i64.const 0xffffffff))
      (then (return (i64.const -1))))
    (struct.get $value $scalar (local.get $v)))

  ;; Separate metadata status avoids reusing payload bits as error sentinels.
  ;; -1 means invalid handle or non-scalar; otherwise kind is 1..7 and the
  ;; independent bit/validity accessors are safe for all raw u64 patterns.
  (func (export "read_numeric_kind") (param $h i64) (result i32)
    (local $v (ref null $value))
    (local.set $v (call $data (local.get $h)))
    (if (i32.ne (call $kind (local.get $v)) (i32.const 1))
      (then (return (i32.const -1))))
    (struct.get $value $numeric_kind (local.get $v)))

  (func (export "read_numeric_bits") (param $h i64) (result i64)
    (local $v (ref null $value))
    (local.set $v (call $data (local.get $h)))
    (if (i32.ne (call $kind (local.get $v)) (i32.const 1))
      (then (return (i64.const 0))))
    (struct.get $value $scalar (local.get $v)))

  (func (export "read_numeric_valid") (param $h i64) (result i32)
    (local $v (ref null $value))
    (local.set $v (call $data (local.get $h)))
    (if (i32.ne (call $kind (local.get $v)) (i32.const 1))
      (then (return (i32.const 0))))
    (struct.get $value $valid (local.get $v)))

  (func (export "release") (param $h i64) (result i32)
    (local $s (ref null $slot)) (local $v (ref null $value))
    (local.set $s (call $get (local.get $h)))
    (if (ref.is_null (local.get $s)) (then (return (i32.const 0))))
    (local.set $v (struct.get $slot $data (local.get $s)))
    (struct.set $slot $data (local.get $s) (ref.null $value))
    (struct.set $slot $token (local.get $s) (i64.const 0))
    (struct.set $slot $next (local.get $s) (global.get $free))
    (global.set $free (i32.wrap_i64 (local.get $h)))
    (global.set $live (i32.sub (global.get $live) (i32.const 1)))
    (call $drop (local.get $v))
    (i32.const 1))

  (func (export "root_kind") (param $h i64) (result i32)
    (call $kind (call $data (local.get $h))))

  (func (export "record_new")
    (param $dest i64) (param $tag0 i64) (param $tag1 i64) (param $tag2 i64)
    (param $arity i32) (result i32)
    (local $v (ref null $value)) (local $cells (ref null $fields))
    (local.set $v (call $data (local.get $dest)))
    (if (i32.eqz (call $empty (local.get $v))) (then (return (i32.const 0))))
    (if (i32.lt_s (local.get $arity) (i32.const 0)) (then (return (i32.const 0))))
    (if (i32.gt_u (local.get $arity) (i32.const 8192)) (then (return (i32.const 0))))
    ;; 2 distinguishes retained-budget rejection from invalid protocol use.
    (if (i64.gt_u
          (i64.add
            (call $retained_bytes)
            (i64.add
              (i64.const 16)
              (i64.mul (i64.extend_i32_u (local.get $arity)) (i64.const 8))))
          (global.get $retained_limit))
      (then (return (i32.const 2))))
    (local.set $cells (array.new_default $fields (local.get $arity)))
    (struct.set $value $kind (local.get $v) (i32.const 4))
    (struct.set $value $scalar (local.get $v) (i64.const 0))
    (struct.set $value $numeric_kind (local.get $v) (i32.const 0))
    (struct.set $value $valid (local.get $v) (i32.const 0))
    (struct.set $value $tag0 (local.get $v) (local.get $tag0))
    (struct.set $value $tag1 (local.get $v) (local.get $tag1))
    (struct.set $value $tag2 (local.get $v) (local.get $tag2))
    (struct.set $value $children (local.get $v) (local.get $cells))
    (global.set $allocated_arrays
      (i64.add (global.get $allocated_arrays) (i64.const 1)))
    (global.set $allocated_fields
      (i64.add (global.get $allocated_fields)
        (i64.extend_i32_u (local.get $arity))))
    (global.set $retained_arrays
      (i64.add (global.get $retained_arrays) (i64.const 1)))
    (global.set $retained_fields
      (i64.add (global.get $retained_fields)
        (i64.extend_i32_u (local.get $arity))))
    (i32.const 1))

  (func (export "record_set_i32")
    (param $dest i64) (param $index i32) (param $n i32) (result i32)
    (local $v (ref null $value)) (local $cells (ref null $fields))
    (local $child (ref null $value))
    (local.set $v (call $data (local.get $dest)))
    (if (i32.eqz (call $building (local.get $v))) (then (return (i32.const 0))))
    (local.set $cells (struct.get $value $children (local.get $v)))
    (if (i32.lt_s (local.get $index) (i32.const 0)) (then (return (i32.const 0))))
    (if (i32.ge_u (local.get $index) (array.len (local.get $cells)))
      (then (return (i32.const 0))))
    (if (i32.eqz (ref.is_null (array.get $fields (local.get $cells) (local.get $index))))
      (then (return (i32.const 0))))
    (if (i64.gt_u
          (i64.add (call $retained_bytes) (i64.const 64))
          (global.get $retained_limit))
      (then (return (i32.const 2))))
    (local.set $child
      (struct.new $value
        (i32.const 1)
        (i64.const 1)
        (ref.null $value)
        (i64.extend_i32_u (local.get $n))
        (i32.const 2)
        (i32.const 1)
        (i64.const 0)
        (i64.const 0)
        (i64.const 0)
        (ref.null $fields)))
    (global.set $allocated_nodes
      (i64.add (global.get $allocated_nodes) (i64.const 1)))
    (global.set $retained_nodes
      (i64.add (global.get $retained_nodes) (i64.const 1)))
    (array.set $fields (local.get $cells) (local.get $index) (local.get $child))
    (i32.const 1))

  (func (export "record_set_numeric")
    (param $dest i64) (param $index i32) (param $kind i32)
    (param $bits i64) (param $valid i32) (result i32)
    (local $v (ref null $value)) (local $cells (ref null $fields))
    (local $child (ref null $value))
    (local.set $v (call $data (local.get $dest)))
    (if (i32.eqz (call $building (local.get $v))) (then (return (i32.const 0))))
    (local.set $cells (struct.get $value $children (local.get $v)))
    (if (i32.lt_s (local.get $index) (i32.const 0)) (then (return (i32.const 0))))
    (if (i32.ge_u (local.get $index) (array.len (local.get $cells)))
      (then (return (i32.const 0))))
    (if (i32.eqz (ref.is_null (array.get $fields (local.get $cells) (local.get $index))))
      (then (return (i32.const 0))))
    (if (i32.lt_u (local.get $kind) (i32.const 1)) (then (return (i32.const 0))))
    (if (i32.gt_u (local.get $kind) (i32.const 7)) (then (return (i32.const 0))))
    (if (i32.gt_u (local.get $valid) (i32.const 1)) (then (return (i32.const 0))))
    (if (i64.gt_u
          (i64.add (call $retained_bytes) (i64.const 64))
          (global.get $retained_limit))
      (then (return (i32.const 2))))
    (local.set $child
      (struct.new $value
        (i32.const 1)
        (i64.const 1)
        (ref.null $value)
        (local.get $bits)
        (local.get $kind)
        (local.get $valid)
        (i64.const 0)
        (i64.const 0)
        (i64.const 0)
        (ref.null $fields)))
    (global.set $allocated_nodes
      (i64.add (global.get $allocated_nodes) (i64.const 1)))
    (global.set $retained_nodes
      (i64.add (global.get $retained_nodes) (i64.const 1)))
    (array.set $fields (local.get $cells) (local.get $index) (local.get $child))
    (i32.const 1))

  (func (export "record_set_unit") (param $dest i64) (param $index i32) (result i32)
    (local $v (ref null $value)) (local $cells (ref null $fields))
    (local.set $v (call $data (local.get $dest)))
    (if (i32.eqz (call $building (local.get $v))) (then (return (i32.const 0))))
    (local.set $cells (struct.get $value $children (local.get $v)))
    (if (i32.lt_s (local.get $index) (i32.const 0)) (then (return (i32.const 0))))
    (if (i32.ge_u (local.get $index) (array.len (local.get $cells)))
      (then (return (i32.const 0))))
    (if (i32.eqz (ref.is_null (array.get $fields (local.get $cells) (local.get $index))))
      (then (return (i32.const 0))))
    (array.set $fields (local.get $cells) (local.get $index) (global.get $unit))
    (i32.const 1))

  (func (export "record_set_alias")
    (param $dest i64) (param $index i32) (param $src i64) (result i32)
    (local $v (ref null $value)) (local $cells (ref null $fields))
    (local $sv (ref null $value))
    (local.set $v (call $data (local.get $dest)))
    (if (i32.eqz (call $building (local.get $v))) (then (return (i32.const 0))))
    (local.set $cells (struct.get $value $children (local.get $v)))
    (if (i32.lt_s (local.get $index) (i32.const 0)) (then (return (i32.const 0))))
    (if (i32.ge_u (local.get $index) (array.len (local.get $cells)))
      (then (return (i32.const 0))))
    (if (i32.eqz (ref.is_null (array.get $fields (local.get $cells) (local.get $index))))
      (then (return (i32.const 0))))
    (local.set $sv (call $data (local.get $src)))
    (if (i32.eqz (call $initialized (local.get $sv))) (then (return (i32.const 0))))
    (call $inc (local.get $sv))
    (array.set $fields (local.get $cells) (local.get $index) (local.get $sv))
    (i32.const 1))

  (func (export "record_seal") (param $dest i64) (result i32)
    (local $v (ref null $value)) (local $cells (ref null $fields))
    (local $i i32) (local $len i32)
    (local.set $v (call $data (local.get $dest)))
    (if (i32.eqz (call $building (local.get $v))) (then (return (i32.const 0))))
    (local.set $cells (struct.get $value $children (local.get $v)))
    (if (ref.is_null (local.get $cells)) (then (return (i32.const 0))))
    (local.set $len (array.len (local.get $cells)))
    (local.set $i (i32.const 0))
    (block $done
      (loop $next
        (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
        (if (ref.is_null (array.get $fields (local.get $cells) (local.get $i)))
          (then (return (i32.const 0))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next)))
    (struct.set $value $kind (local.get $v) (i32.const 2))
    (i32.const 1))

  (func (export "field_count") (param $h i64) (result i32)
    (local $v (ref null $value)) (local $cells (ref null $fields))
    (local.set $v (call $data (local.get $h)))
    (if (i32.eqz (call $sealed (local.get $v))) (then (return (i32.const -1))))
    (local.set $cells (struct.get $value $children (local.get $v)))
    (if (ref.is_null (local.get $cells)) (then (return (i32.const -1))))
    (array.len (local.get $cells)))

  (func $sealed_field (param $v (ref null $value)) (param $index i32) (result (ref null $value))
    (local $cells (ref null $fields))
    (if (i32.eqz (call $sealed (local.get $v))) (then (return (ref.null $value))))
    (local.set $cells (struct.get $value $children (local.get $v)))
    (if (ref.is_null (local.get $cells)) (then (return (ref.null $value))))
    (if (i32.lt_s (local.get $index) (i32.const 0)) (then (return (ref.null $value))))
    (if (i32.ge_u (local.get $index) (array.len (local.get $cells)))
      (then (return (ref.null $value))))
    (array.get $fields (local.get $cells) (local.get $index)))

  (func (export "field_kind") (param $h i64) (param $index i32) (result i32)
    (local $v (ref null $value)) (local $child (ref null $value))
    (local.set $v (call $data (local.get $h)))
    (local.set $child (call $sealed_field (local.get $v) (local.get $index)))
    (if (ref.is_null (local.get $child)) (then (return (i32.const -1))))
    (call $kind (local.get $child)))

  (func (export "field_i32") (param $h i64) (param $index i32) (result i64)
    (local $v (ref null $value)) (local $child (ref null $value))
    (local.set $v (call $data (local.get $h)))
    (local.set $child (call $sealed_field (local.get $v) (local.get $index)))
    (if (i32.ne (call $kind (local.get $child)) (i32.const 1))
      (then (return (i64.const -1))))
    (if (i32.ne (struct.get $value $numeric_kind (local.get $child)) (i32.const 2))
      (then (return (i64.const -1))))
    (if (i32.eqz (struct.get $value $valid (local.get $child)))
      (then (return (i64.const -1))))
    (if (i64.gt_u (struct.get $value $scalar (local.get $child)) (i64.const 0xffffffff))
      (then (return (i64.const -1))))
    (struct.get $value $scalar (local.get $child)))

  (func (export "field_numeric_kind")
    (param $h i64) (param $index i32) (result i32)
    (local $v (ref null $value)) (local $child (ref null $value))
    (local.set $v (call $data (local.get $h)))
    (local.set $child (call $sealed_field (local.get $v) (local.get $index)))
    (if (i32.ne (call $kind (local.get $child)) (i32.const 1))
      (then (return (i32.const -1))))
    (struct.get $value $numeric_kind (local.get $child)))

  (func (export "field_numeric_bits")
    (param $h i64) (param $index i32) (result i64)
    (local $v (ref null $value)) (local $child (ref null $value))
    (local.set $v (call $data (local.get $h)))
    (local.set $child (call $sealed_field (local.get $v) (local.get $index)))
    (if (i32.ne (call $kind (local.get $child)) (i32.const 1))
      (then (return (i64.const 0))))
    (struct.get $value $scalar (local.get $child)))

  (func (export "field_numeric_valid")
    (param $h i64) (param $index i32) (result i32)
    (local $v (ref null $value)) (local $child (ref null $value))
    (local.set $v (call $data (local.get $h)))
    (local.set $child (call $sealed_field (local.get $v) (local.get $index)))
    (if (i32.ne (call $kind (local.get $child)) (i32.const 1))
      (then (return (i32.const 0))))
    (struct.get $value $valid (local.get $child)))

  (func (export "field_alias")
    (param $dest i64) (param $h i64) (param $index i32) (result i32)
    (local $ds (ref null $slot)) (local $dv (ref null $value))
    (local $v (ref null $value)) (local $child (ref null $value))
    (local.set $ds (call $get (local.get $dest)))
    (if (ref.is_null (local.get $ds)) (then (return (i32.const 0))))
    (local.set $dv (struct.get $slot $data (local.get $ds)))
    (if (i32.eqz (call $empty (local.get $dv))) (then (return (i32.const 0))))
    (local.set $v (call $data (local.get $h)))
    (local.set $child (call $sealed_field (local.get $v) (local.get $index)))
    (if (ref.is_null (local.get $child)) (then (return (i32.const 0))))
    (if (i32.eqz (call $initialized (local.get $child))) (then (return (i32.const 0))))
    (call $inc (local.get $child))
    (struct.set $slot $data (local.get $ds) (local.get $child))
    (call $drop (local.get $dv))
    (i32.const 1))

  (func (export "tag_word_valid")
    (param $h i64) (param $word i32) (result i32)
    (local $v (ref null $value))
    (local.set $v (call $data (local.get $h)))
    (if (i32.eqz (call $sealed (local.get $v))) (then (return (i32.const 0))))
    (if (i32.lt_s (local.get $word) (i32.const 0)) (then (return (i32.const 0))))
    (if (i32.ge_u (local.get $word) (i32.const 3)) (then (return (i32.const 0))))
    (i32.const 1))

  ;; Three opaque i64 words are provisional pending the shared ADT operation
  ;; pin. DeclarationId already embeds its module owner; an extra independent
  ;; u64 owner is not assumed. Callers must check tag_word_valid first.
  (func (export "tag_word") (param $h i64) (param $word i32) (result i64)
    (local $v (ref null $value))
    (local.set $v (call $data (local.get $h)))
    (if (i32.eqz (call $sealed (local.get $v))) (then (return (i64.const 0))))
    (if (i32.eq (local.get $word) (i32.const 0))
      (then (return (struct.get $value $tag0 (local.get $v)))))
    (if (i32.eq (local.get $word) (i32.const 1))
      (then (return (struct.get $value $tag1 (local.get $v)))))
    (if (i32.eq (local.get $word) (i32.const 2))
      (then (return (struct.get $value $tag2 (local.get $v)))))
    (i64.const 0))

  (func (export "same") (param $a i64) (param $b i64) (result i32)
    (local $av (ref null $value)) (local $bv (ref null $value))
    (local.set $av (call $data (local.get $a)))
    (local.set $bv (call $data (local.get $b)))
    (if (i32.or
          (i32.eqz (call $initialized (local.get $av)))
          (i32.eqz (call $initialized (local.get $bv))))
      (then (return (i32.const -1))))
    (if (ref.eq (local.get $av) (local.get $bv))
      (then (return (i32.const 1))))
    (i32.const 0))

  (func (export "live_roots") (result i32)
    (global.get $live))

  (func (export "allocated_nodes") (result i64)
    (global.get $allocated_nodes))

  (func (export "allocated_fields") (result i64)
    (global.get $allocated_fields))

  (func (export "allocated_arrays") (result i64)
    (global.get $allocated_arrays))

  (func (export "retained_nodes") (result i64)
    (global.get $retained_nodes))

  (func (export "retained_fields") (result i64)
    (global.get $retained_fields))

  (func (export "retained_arrays") (result i64)
    (global.get $retained_arrays))

  (func (export "retained_bytes") (result i64)
    (call $retained_bytes))

  (func (export "set_retained_limit") (param $limit i64) (result i32)
    (if (i64.lt_u (local.get $limit) (call $retained_bytes))
      (then (return (i32.const 0))))
    (global.set $retained_limit (local.get $limit))
    (i32.const 1)))
