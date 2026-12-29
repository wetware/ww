//! Exercise the private shell library without a component or Host imports.
use wasmtime::{Config, Engine, Instance, Module, Store};

#[test]
fn shell_roots_reject_stale_handles_and_retain_aliases() -> wasmtime::Result<()> {
    let engine = Engine::new(Config::new().wasm_gc(true))?;
    let module = Module::new(&engine, include_str!("../glia/shell-cell/heap.wat"))?;
    let mut store = Store::new(&engine, ());
    let heap = Instance::new(&mut store, &module, &[])?;
    let reserve = heap.get_typed_func::<(), i64>(&mut store, "reserve")?;
    let put = heap.get_typed_func::<(i64, i32), i32>(&mut store, "put")?;
    let alias = heap.get_typed_func::<(i64, i64), i32>(&mut store, "alias")?;
    let read = heap.get_typed_func::<i64, i64>(&mut store, "read")?;
    let release = heap.get_typed_func::<i64, i32>(&mut store, "release")?;

    for invalid in [0, -1] {
        assert_eq!(read.call(&mut store, invalid)?, -1);
        assert_eq!(put.call(&mut store, (invalid, 42))?, 0);
        assert_eq!(release.call(&mut store, invalid)?, 0);
    }

    let mut roots = Vec::new();
    for _ in 0..4096 {
        let handle = reserve.call(&mut store, ())?;
        assert_ne!(handle, 0);
        roots.push(handle);
    }
    assert_eq!(reserve.call(&mut store, ())?, 0);

    let original = roots[0];
    let saved = roots[1];
    assert_eq!(read.call(&mut store, original)?, -1);
    assert_eq!(alias.call(&mut store, (saved, original))?, 0);
    assert_eq!(put.call(&mut store, (original, -1))?, 1);
    assert_eq!(put.call(&mut store, (original, 0))?, 0);
    assert_eq!(alias.call(&mut store, (saved, original))?, 1);
    assert_eq!(alias.call(&mut store, (saved, original))?, 0);
    assert_eq!(release.call(&mut store, original)?, 1);
    assert_eq!(release.call(&mut store, original)?, 0);
    assert_eq!(read.call(&mut store, original)?, -1);

    // Reuse the only free slot. No operation on the old handle can touch it.
    let replacement = reserve.call(&mut store, ())?;
    assert_ne!(replacement, 0);
    assert_ne!(replacement, original);
    roots[0] = replacement;
    assert_eq!(put.call(&mut store, (original, 123))?, 0);
    assert_eq!(alias.call(&mut store, (original, saved))?, 0);
    assert_eq!(put.call(&mut store, (replacement, i32::MIN))?, 1);
    assert_eq!(alias.call(&mut store, (roots[2], original))?, 0);
    assert_eq!(put.call(&mut store, (roots[2], 0))?, 1);
    assert_eq!(read.call(&mut store, original)?, -1);
    assert_eq!(release.call(&mut store, original)?, 0);
    assert_eq!(reserve.call(&mut store, ())?, 0);

    store.gc(None)?;
    assert_eq!(read.call(&mut store, saved)?, i64::from(u32::MAX));
    assert_eq!(read.call(&mut store, replacement)?, 1 << 31);
    assert_eq!(read.call(&mut store, roots[2])?, 0);
    for root in roots {
        assert_eq!(release.call(&mut store, root)?, 1);
    }
    Ok(())
}
