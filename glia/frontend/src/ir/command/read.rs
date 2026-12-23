//! ABI v2 owns stream lifetime and sticky terminal status. The command
//! owns one cursor over [32,4128), disjoint from scratch and write byte 16.
pub(super) const IMPORT: &str = r#"  (import "glia.command.v2" "read" (func $refill (param i32 i32) (result i32)))
"#;

// A second invocation must not observe buffered data from the first.
pub(super) const RESET: &str = "    i32.const 0
    global.set $next
    i32.const 0
    global.set $limit
";

// A positive count authorizes exactly that prefix. One refill suffices
// even on a short transfer. Return 256 for None, -1 for ReadError.
pub(super) const READER: &str = "  (global $next (mut i32) (i32.const 0))
  (global $limit (mut i32) (i32.const 0))
  (func $byte (result i32) (local $n i32)
    global.get $next
    global.get $limit
    i32.eq
    if
      i32.const 32
      i32.const 4096
      call $refill
      local.tee $n
      i32.const 0
      i32.le_s
      if
        i32.const 256
        i32.const -1
        local.get $n
        i32.eqz
        select
        return
      end
      i32.const 32
      global.set $next
      local.get $n
      i32.const 32
      i32.add
      global.set $limit
    end
    global.get $next
    i32.load8_u
    global.get $next
    i32.const 1
    i32.add
    global.set $next
  )
";

pub(super) const INSTRUCTIONS: usize = 31 + 4;
