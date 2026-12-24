//! Private byte-exact UTF-8 range comparison. Both ranges point into the
//! command's immutable data segment. The helper never allocates or copies.
pub(super) const HELPER: &str = r#"  (func $bytes_equal (param i32 i32 i32 i32) (result i32)
    local.get 1
    local.get 3
    i32.ne
    if
    i32.const 0
    return
    end
    block
    loop
    local.get 1
    i32.eqz
    br_if 1
    local.get 0
    i32.load8_u
    local.get 2
    i32.load8_u
    i32.ne
    if
    i32.const 0
    return
    end
    local.get 0
    i32.const 1
    i32.add
    local.set 0
    local.get 2
    i32.const 1
    i32.add
    local.set 2
    local.get 1
    i32.const 1
    i32.sub
    local.set 1
    br 0
    end
    end
    i32.const 1
  )
"#;

pub(super) const INSTRUCTIONS: usize = 37;
pub(super) const MACHINE: usize = 2;
