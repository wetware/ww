//! Exercise the library in isolation and through the statically composed Cell.
use super::pipes;
use glia_shell::{
    transport::{Action, Change, Client, Event},
    Outcome, PasteFraming,
};
use std::{collections::VecDeque, num::NonZeroU64};
use wasmtime::{Config, Engine, Instance, Module, Store};
use ww::system_capnp::{byte_stream, runtime};

#[test]
fn shell_roots_reject_stale_handles_and_retain_aliases() -> wasmtime::Result<()> {
    let engine = Engine::new(Config::new().wasm_gc(true))?;
    let module = Module::new(&engine, include_str!("../../glia/shell-cell/heap.wat"))?;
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

    store.gc(None)?;
    let original = roots[0];
    let saved = roots[1];
    assert_eq!(read.call(&mut store, original)?, -1);
    assert_eq!(alias.call(&mut store, (saved, original))?, 0);
    assert_eq!(put.call(&mut store, (original, -1))?, 1);
    assert_eq!(put.call(&mut store, (original, 0))?, 0);
    assert_eq!(alias.call(&mut store, (saved, original))?, 1);
    assert_eq!(alias.call(&mut store, (saved, original))?, 0);
    assert_eq!(put.call(&mut store, (saved, 3))?, 0);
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

struct TestHeap {
    store: Store<()>,
    heap: Instance,
}

impl TestHeap {
    fn new() -> wasmtime::Result<Self> {
        let engine = Engine::new(Config::new().wasm_gc(true))?;
        let module = Module::new(&engine, include_str!("../../glia/shell-cell/heap.wat"))?;
        let mut store = Store::new(&engine, ());
        let heap = Instance::new(&mut store, &module, &[])?;
        Ok(Self { store, heap })
    }

    fn reserve(&mut self) -> wasmtime::Result<i64> {
        self.heap
            .get_typed_func::<(), i64>(&mut self.store, "reserve")?
            .call(&mut self.store, ())
    }

    fn release(&mut self, handle: i64) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<i64, i32>(&mut self.store, "release")?
            .call(&mut self.store, handle)
    }

    fn put(&mut self, handle: i64, value: i32) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i32), i32>(&mut self.store, "put")?
            .call(&mut self.store, (handle, value))
    }

    fn read(&mut self, handle: i64) -> wasmtime::Result<i64> {
        self.heap
            .get_typed_func::<i64, i64>(&mut self.store, "read")?
            .call(&mut self.store, handle)
    }

    fn put_numeric(
        &mut self,
        handle: i64,
        kind: i32,
        bits: i64,
        valid: i32,
    ) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i32, i64, i32), i32>(&mut self.store, "put_numeric")?
            .call(&mut self.store, (handle, kind, bits, valid))
    }

    fn read_numeric_kind(&mut self, handle: i64) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<i64, i32>(&mut self.store, "read_numeric_kind")?
            .call(&mut self.store, handle)
    }

    fn read_numeric_bits(&mut self, handle: i64) -> wasmtime::Result<i64> {
        self.heap
            .get_typed_func::<i64, i64>(&mut self.store, "read_numeric_bits")?
            .call(&mut self.store, handle)
    }

    fn read_numeric_valid(&mut self, handle: i64) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<i64, i32>(&mut self.store, "read_numeric_valid")?
            .call(&mut self.store, handle)
    }

    fn record_set_numeric(
        &mut self,
        dest: i64,
        index: i32,
        kind: i32,
        bits: i64,
        valid: i32,
    ) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i32, i32, i64, i32), i32>(
                &mut self.store,
                "record_set_numeric",
            )?
            .call(&mut self.store, (dest, index, kind, bits, valid))
    }

    fn field_numeric_kind(&mut self, handle: i64, index: i32) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i32), i32>(&mut self.store, "field_numeric_kind")?
            .call(&mut self.store, (handle, index))
    }

    fn field_numeric_bits(&mut self, handle: i64, index: i32) -> wasmtime::Result<i64> {
        self.heap
            .get_typed_func::<(i64, i32), i64>(&mut self.store, "field_numeric_bits")?
            .call(&mut self.store, (handle, index))
    }

    fn field_numeric_valid(&mut self, handle: i64, index: i32) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i32), i32>(&mut self.store, "field_numeric_valid")?
            .call(&mut self.store, (handle, index))
    }

    fn alias(&mut self, dest: i64, source: i64) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i64), i32>(&mut self.store, "alias")?
            .call(&mut self.store, (dest, source))
    }

    fn root_kind(&mut self, handle: i64) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<i64, i32>(&mut self.store, "root_kind")?
            .call(&mut self.store, handle)
    }

    fn record_new(
        &mut self,
        dest: i64,
        tag0: i64,
        tag1: i64,
        tag2: i64,
        arity: i32,
    ) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i64, i64, i64, i32), i32>(&mut self.store, "record_new")?
            .call(&mut self.store, (dest, tag0, tag1, tag2, arity))
    }

    fn record_set_i32(&mut self, dest: i64, index: i32, value: i32) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i32, i32), i32>(&mut self.store, "record_set_i32")?
            .call(&mut self.store, (dest, index, value))
    }

    fn record_set_unit(&mut self, dest: i64, index: i32) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i32), i32>(&mut self.store, "record_set_unit")?
            .call(&mut self.store, (dest, index))
    }

    fn record_set_alias(&mut self, dest: i64, index: i32, source: i64) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i32, i64), i32>(&mut self.store, "record_set_alias")?
            .call(&mut self.store, (dest, index, source))
    }

    fn record_seal(&mut self, dest: i64) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<i64, i32>(&mut self.store, "record_seal")?
            .call(&mut self.store, dest)
    }

    fn field_count(&mut self, handle: i64) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<i64, i32>(&mut self.store, "field_count")?
            .call(&mut self.store, handle)
    }

    fn field_kind(&mut self, handle: i64, index: i32) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i32), i32>(&mut self.store, "field_kind")?
            .call(&mut self.store, (handle, index))
    }

    fn field_i32(&mut self, handle: i64, index: i32) -> wasmtime::Result<i64> {
        self.heap
            .get_typed_func::<(i64, i32), i64>(&mut self.store, "field_i32")?
            .call(&mut self.store, (handle, index))
    }

    fn field_alias(&mut self, dest: i64, handle: i64, index: i32) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i64, i32), i32>(&mut self.store, "field_alias")?
            .call(&mut self.store, (dest, handle, index))
    }

    fn tag_word(&mut self, handle: i64, word: i32) -> wasmtime::Result<i64> {
        self.heap
            .get_typed_func::<(i64, i32), i64>(&mut self.store, "tag_word")?
            .call(&mut self.store, (handle, word))
    }

    fn tag_word_valid(&mut self, handle: i64, word: i32) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i32), i32>(&mut self.store, "tag_word_valid")?
            .call(&mut self.store, (handle, word))
    }

    fn same(&mut self, left: i64, right: i64) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(i64, i64), i32>(&mut self.store, "same")?
            .call(&mut self.store, (left, right))
    }

    fn live_roots(&mut self) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<(), i32>(&mut self.store, "live_roots")?
            .call(&mut self.store, ())
    }

    fn allocated_nodes(&mut self) -> wasmtime::Result<i64> {
        self.heap
            .get_typed_func::<(), i64>(&mut self.store, "allocated_nodes")?
            .call(&mut self.store, ())
    }

    fn allocated_fields(&mut self) -> wasmtime::Result<i64> {
        self.heap
            .get_typed_func::<(), i64>(&mut self.store, "allocated_fields")?
            .call(&mut self.store, ())
    }

    fn allocated_arrays(&mut self) -> wasmtime::Result<i64> {
        self.heap
            .get_typed_func::<(), i64>(&mut self.store, "allocated_arrays")?
            .call(&mut self.store, ())
    }

    fn retained_nodes(&mut self) -> wasmtime::Result<i64> {
        self.heap
            .get_typed_func::<(), i64>(&mut self.store, "retained_nodes")?
            .call(&mut self.store, ())
    }

    fn retained_fields(&mut self) -> wasmtime::Result<i64> {
        self.heap
            .get_typed_func::<(), i64>(&mut self.store, "retained_fields")?
            .call(&mut self.store, ())
    }

    fn retained_arrays(&mut self) -> wasmtime::Result<i64> {
        self.heap
            .get_typed_func::<(), i64>(&mut self.store, "retained_arrays")?
            .call(&mut self.store, ())
    }

    fn retained_bytes(&mut self) -> wasmtime::Result<i64> {
        self.heap
            .get_typed_func::<(), i64>(&mut self.store, "retained_bytes")?
            .call(&mut self.store, ())
    }

    fn set_retained_limit(&mut self, limit: i64) -> wasmtime::Result<i32> {
        self.heap
            .get_typed_func::<i64, i32>(&mut self.store, "set_retained_limit")?
            .call(&mut self.store, limit)
    }

    fn gc(&mut self) -> wasmtime::Result<()> {
        self.store.gc(None)?;
        Ok(())
    }
}

#[test]
fn composite_roots_preserve_shared_payloads_and_transaction_boundaries() -> wasmtime::Result<()> {
    let mut heap = TestHeap::new()?;

    for invalid in [0, -1] {
        assert_eq!(heap.root_kind(invalid)?, -1);
        assert_eq!(heap.record_new(invalid, 1, 2, 3, 1)?, 0);
        assert_eq!(heap.field_count(invalid)?, -1);
        assert_eq!(heap.field_kind(invalid, 0)?, -1);
        assert_eq!(heap.field_i32(invalid, 0)?, -1);
        assert_eq!(heap.field_alias(0, invalid, 0)?, 0);
        assert_eq!(heap.tag_word_valid(invalid, 0)?, 0);
        assert_eq!(heap.tag_word(invalid, 0)?, 0);
        assert_eq!(heap.same(invalid, invalid)?, -1);
        assert_eq!(heap.read(invalid)?, -1);
    }

    let leaf = heap.reserve()?;
    let leaf_alias = heap.reserve()?;
    let parent = heap.reserve()?;
    let parent_alias = heap.reserve()?;
    let parent_child = heap.reserve()?;
    let scalar = heap.reserve()?;
    let scalar_alias = heap.reserve()?;
    let unit_alias = heap.reserve()?;
    let failed = heap.reserve()?;
    let probe = heap.reserve()?;
    assert_eq!(heap.put(scalar, -1)?, 1);

    assert_eq!(heap.record_new(leaf, 0x11, -2, 0x33, 3)?, 1);
    assert_eq!(heap.record_set_i32(leaf, 0, 42)?, 1);
    assert_eq!(heap.record_set_i32(leaf, 0, 7)?, 0);
    assert_eq!(heap.record_set_unit(leaf, 1)?, 1);
    assert_eq!(heap.record_set_alias(leaf, 2, scalar)?, 1);
    assert_eq!(heap.record_set_alias(leaf, 2, scalar)?, 0);
    assert_eq!(heap.record_set_i32(leaf, 3, 1)?, 0);
    assert_eq!(heap.record_set_i32(leaf, -1, 1)?, 0);
    assert_eq!(heap.record_seal(leaf)?, 1);
    assert_eq!(heap.record_seal(leaf)?, 0);
    assert_eq!(heap.record_new(leaf, 0, 0, 0, 0)?, 0);
    assert_eq!(heap.put(leaf, 0)?, 0);
    assert_eq!(heap.record_set_i32(leaf, 0, 1)?, 0);
    assert_eq!(heap.root_kind(leaf)?, 2);
    assert_eq!(heap.field_count(leaf)?, 3);
    assert_eq!(heap.field_kind(leaf, 0)?, 1);
    assert_eq!(heap.field_kind(leaf, 1)?, 3);
    assert_eq!(heap.field_kind(leaf, 2)?, 1);
    assert_eq!(heap.field_i32(leaf, 0)?, 42);
    assert_eq!(heap.field_i32(leaf, 1)?, -1);
    assert_eq!(heap.field_i32(leaf, 2)?, i64::from(u32::MAX));
    assert_eq!(heap.field_kind(leaf, 3)?, -1);
    assert_eq!(heap.read(leaf)?, -1);
    for word in [0, 1, 2] {
        assert_eq!(heap.tag_word_valid(leaf, word)?, 1);
    }
    for word in [-1, 3] {
        assert_eq!(heap.tag_word_valid(leaf, word)?, 0);
        assert_eq!(heap.tag_word(leaf, word)?, 0);
    }
    assert_eq!(heap.tag_word(leaf, 0)?, 0x11);
    assert_eq!(heap.tag_word(leaf, 1)?, -2);
    assert_eq!(heap.tag_word(leaf, 2)?, 0x33);

    assert_eq!(heap.alias(leaf_alias, leaf)?, 1);
    assert_eq!(heap.alias(leaf_alias, leaf)?, 0);
    assert_eq!(heap.same(leaf, leaf_alias)?, 1);
    assert_eq!(heap.field_alias(unit_alias, leaf, 1)?, 1);
    assert_eq!(heap.root_kind(unit_alias)?, 3);
    assert_eq!(heap.field_alias(scalar_alias, leaf, 2)?, 1);
    assert_eq!(heap.read(scalar_alias)?, i64::from(u32::MAX));
    assert_eq!(heap.same(scalar_alias, scalar)?, 1);

    assert_eq!(heap.record_new(parent, 9, 8, 7, 2)?, 1);
    assert_eq!(heap.record_set_alias(parent, 0, leaf)?, 1);
    assert_eq!(heap.record_set_unit(parent, 1)?, 1);
    assert_eq!(heap.record_seal(parent)?, 1);
    assert_eq!(heap.alias(parent_alias, parent)?, 1);
    assert_eq!(heap.same(parent, parent_alias)?, 1);
    assert_eq!(heap.field_count(parent_alias)?, 2);

    let nodes_before_alias = heap.allocated_nodes()?;
    let fields_before_alias = heap.allocated_fields()?;
    let arrays_before_alias = heap.allocated_arrays()?;
    assert_eq!(heap.field_alias(parent_child, parent_alias, 0)?, 1);
    assert_eq!(heap.same(parent_child, leaf_alias)?, 1);
    assert_eq!(heap.allocated_nodes()?, nodes_before_alias);
    assert_eq!(heap.allocated_fields()?, fields_before_alias);
    assert_eq!(heap.allocated_arrays()?, arrays_before_alias);

    // Releasing the defining roots must not invalidate a shared graph.
    assert_eq!(heap.release(leaf)?, 1);
    assert_eq!(heap.release(scalar)?, 1);
    assert_eq!(heap.release(parent)?, 1);
    heap.gc()?;
    assert_eq!(heap.root_kind(leaf)?, -1);
    assert_eq!(heap.root_kind(scalar)?, -1);
    assert_eq!(heap.field_count(leaf_alias)?, 3);
    assert_eq!(heap.field_i32(leaf_alias, 0)?, 42);
    assert_eq!(heap.field_i32(parent_child, 0)?, 42);
    assert_eq!(heap.same(leaf_alias, parent_child)?, 1);
    assert_eq!(heap.root_kind(parent_alias)?, 2);

    // An unsealed record is never visible through alias/projection. Empty
    // destinations remain reusable after those rejections, and abandoning
    // the reserved root releases its unpublished builder and charge.
    assert_eq!(heap.record_new(failed, 4, 5, 6, 2)?, 1);
    assert_eq!(heap.record_set_i32(failed, 0, 9)?, 1);
    assert_eq!(heap.field_count(failed)?, -1);
    assert_eq!(heap.field_kind(failed, 0)?, -1);
    assert_eq!(heap.tag_word_valid(failed, 0)?, 0);
    assert_eq!(heap.field_alias(probe, failed, 0)?, 0);
    assert_eq!(heap.alias(probe, failed)?, 0);
    assert_eq!(heap.put(probe, 11)?, 1);
    assert_eq!(heap.read(probe)?, 11);
    assert_eq!(heap.same(failed, failed)?, -1);
    assert_eq!(heap.record_seal(failed)?, 0);
    assert_eq!(heap.release(failed)?, 1);
    assert_eq!(heap.root_kind(failed)?, -1);
    heap.gc()?;

    // Reuse the freed slot; the stale handle stays invalid, and an arity
    // failure leaves a reserved root empty and reusable.
    let reused = heap.reserve()?;
    assert_ne!(reused, failed);
    assert_eq!(heap.record_new(reused, 1, 2, 3, 8193)?, 0);
    assert_eq!(heap.root_kind(reused)?, 0);
    assert_eq!(heap.put(reused, 5)?, 1);
    assert_eq!(heap.read(reused)?, 5);
    assert_eq!(heap.record_new(failed, 1, 2, 3, 0)?, 0);
    assert_eq!(heap.release(failed)?, 0);
    assert_eq!(heap.release(reused)?, 1);

    for root in [
        leaf_alias,
        parent_alias,
        parent_child,
        scalar_alias,
        unit_alias,
        probe,
    ] {
        assert_eq!(heap.release(root)?, 1);
    }
    assert_eq!(heap.live_roots()?, 0);
    assert_eq!(heap.retained_nodes()?, 0);
    assert_eq!(heap.retained_fields()?, 0);
    assert_eq!(heap.retained_arrays()?, 0);
    heap.gc()?;
    assert_eq!(heap.live_roots()?, 0);
    assert_eq!(heap.retained_nodes()?, 0);
    assert_eq!(heap.allocated_nodes()?, 13);
    assert_eq!(heap.allocated_fields()?, 7);
    assert_eq!(heap.allocated_arrays()?, 3);
    Ok(())
}

#[test]
fn composite_rejections_guard_empty_fields_and_reserved_destinations() -> wasmtime::Result<()> {
    let mut heap = TestHeap::new()?;

    // A self-reference is refused because the source is an unsealed builder,
    // leaving the empty field available for a real value.
    let selfref = heap.reserve()?;
    assert_eq!(heap.record_new(selfref, 1, 2, 3, 1)?, 1);
    assert_eq!(heap.record_set_alias(selfref, 0, selfref)?, 0);
    assert_eq!(heap.record_set_i32(selfref, 0, 7)?, 1);
    assert_eq!(heap.record_seal(selfref)?, 1);
    assert_eq!(heap.field_i32(selfref, 0)?, 7);
    assert_eq!(heap.release(selfref)?, 1);

    // Alias and projection reject an unsealed source into empty reserved
    // destinations, and both destinations remain usable.
    let builder = heap.reserve()?;
    assert_eq!(heap.record_new(builder, 4, 5, 6, 1)?, 1);
    let alias_dest = heap.reserve()?;
    let field_dest = heap.reserve()?;
    assert_eq!(heap.alias(alias_dest, builder)?, 0);
    assert_eq!(heap.field_alias(field_dest, builder, 0)?, 0);
    assert_eq!(heap.put(alias_dest, 8)?, 1);
    assert_eq!(heap.read(alias_dest)?, 8);
    assert_eq!(heap.put(field_dest, 9)?, 1);
    assert_eq!(heap.read(field_dest)?, 9);
    assert_eq!(heap.release(alias_dest)?, 1);
    assert_eq!(heap.release(field_dest)?, 1);
    assert_eq!(heap.release(builder)?, 1);

    // Out-of-range projections leave the empty destination reusable.
    let sealed = heap.reserve()?;
    assert_eq!(heap.record_new(sealed, 7, 8, 9, 1)?, 1);
    assert_eq!(heap.record_set_i32(sealed, 0, 3)?, 1);
    assert_eq!(heap.record_seal(sealed)?, 1);
    let out_dest = heap.reserve()?;
    assert_eq!(heap.field_alias(out_dest, sealed, 1)?, 0);
    assert_eq!(heap.field_alias(out_dest, sealed, -1)?, 0);
    assert_eq!(heap.put(out_dest, 10)?, 1);
    assert_eq!(heap.read(out_dest)?, 10);
    assert_eq!(heap.release(out_dest)?, 1);
    assert_eq!(heap.release(sealed)?, 1);

    // A failed seal leaves the builder intact and recoverable.
    let recover = heap.reserve()?;
    assert_eq!(heap.record_new(recover, 1, 1, 1, 2)?, 1);
    assert_eq!(heap.record_set_i32(recover, 0, 1)?, 1);
    assert_eq!(heap.record_seal(recover)?, 0);
    assert_eq!(heap.field_count(recover)?, -1);
    assert_eq!(heap.record_set_i32(recover, 1, 2)?, 1);
    assert_eq!(heap.record_seal(recover)?, 1);
    assert_eq!(heap.field_count(recover)?, 2);
    assert_eq!(heap.field_i32(recover, 0)?, 1);
    assert_eq!(heap.field_i32(recover, 1)?, 2);
    assert_eq!(heap.release(recover)?, 1);

    // Zero-arity records seal and project nothing; their tag word is valid.
    let zero = heap.reserve()?;
    assert_eq!(heap.record_new(zero, 0, 0, 0, 0)?, 1);
    assert_eq!(heap.record_seal(zero)?, 1);
    assert_eq!(heap.field_count(zero)?, 0);
    assert_eq!(heap.field_kind(zero, 0)?, -1);
    assert_eq!(heap.tag_word_valid(zero, 0)?, 1);
    assert_eq!(heap.tag_word(zero, 0)?, 0);
    let zero_dest = heap.reserve()?;
    assert_eq!(heap.field_alias(zero_dest, zero, 0)?, 0);
    assert_eq!(heap.put(zero_dest, 11)?, 1);
    assert_eq!(heap.release(zero_dest)?, 1);
    assert_eq!(heap.release(zero)?, 1);

    // The arity boundary rejects 8193 and leaves the reserved root reusable.
    let over = heap.reserve()?;
    assert_eq!(heap.record_new(over, 0, 0, 0, 8193)?, 0);
    assert_eq!(heap.root_kind(over)?, 0);
    assert_eq!(heap.put(over, 12)?, 1);
    assert_eq!(heap.read(over)?, 12);
    assert_eq!(heap.release(over)?, 1);

    assert_eq!(heap.live_roots()?, 0);
    assert_eq!(heap.retained_nodes()?, 0);
    assert_eq!(heap.retained_fields()?, 0);
    assert_eq!(heap.retained_arrays()?, 0);
    heap.gc()?;
    assert_eq!(heap.retained_nodes()?, 0);
    Ok(())
}

#[test]
fn composite_diamond_and_deep_chain_charge_shared_graphs_once() -> wasmtime::Result<()> {
    let mut heap = TestHeap::new()?;

    let leaf = heap.reserve()?;
    assert_eq!(heap.record_new(leaf, 1, 2, 3, 2)?, 1);
    assert_eq!(heap.record_set_i32(leaf, 0, 10)?, 1);
    assert_eq!(heap.record_set_i32(leaf, 1, 11)?, 1);
    assert_eq!(heap.record_seal(leaf)?, 1);
    assert_eq!(heap.retained_nodes()?, 3);
    assert_eq!(heap.retained_fields()?, 2);
    assert_eq!(heap.retained_arrays()?, 1);

    let parent = heap.reserve()?;
    assert_eq!(heap.record_new(parent, 4, 5, 6, 2)?, 1);
    assert_eq!(heap.record_set_alias(parent, 0, leaf)?, 1);
    assert_eq!(heap.record_set_alias(parent, 1, leaf)?, 1);
    assert_eq!(heap.record_seal(parent)?, 1);
    assert_eq!(heap.retained_nodes()?, 4);
    assert_eq!(heap.retained_fields()?, 4);
    assert_eq!(heap.retained_arrays()?, 2);

    let left = heap.reserve()?;
    let right = heap.reserve()?;
    assert_eq!(heap.field_alias(left, parent, 0)?, 1);
    assert_eq!(heap.field_alias(right, parent, 1)?, 1);
    assert_eq!(heap.same(left, leaf)?, 1);
    assert_eq!(heap.same(left, right)?, 1);
    assert_eq!(heap.field_i32(left, 0)?, 10);
    assert_eq!(heap.field_i32(right, 1)?, 11);
    assert_eq!(heap.retained_nodes()?, 4);
    assert_eq!(heap.retained_fields()?, 4);
    assert_eq!(heap.retained_arrays()?, 2);
    assert_eq!(heap.live_roots()?, 4);

    assert_eq!(heap.release(leaf)?, 1);
    assert_eq!(heap.retained_nodes()?, 4);
    assert_eq!(heap.release(parent)?, 1);
    assert_eq!(heap.retained_nodes()?, 3);
    assert_eq!(heap.retained_fields()?, 2);
    assert_eq!(heap.retained_arrays()?, 1);
    assert_eq!(heap.live_roots()?, 2);

    assert_eq!(heap.release(left)?, 1);
    assert_eq!(heap.retained_nodes()?, 3);
    assert_eq!(heap.release(right)?, 1);
    assert_eq!(heap.live_roots()?, 0);
    assert_eq!(heap.retained_nodes()?, 0);
    assert_eq!(heap.retained_fields()?, 0);
    assert_eq!(heap.retained_arrays()?, 0);
    heap.gc()?;
    assert_eq!(heap.retained_nodes()?, 0);

    // Deep retained chains release iteratively without host recursion.
    let mut current = 0;
    for depth in 1..=1024i32 {
        let next = heap.reserve()?;
        assert_eq!(heap.record_new(next, i64::from(depth), 0, 1, 1)?, 1);
        if current == 0 {
            assert_eq!(heap.record_set_i32(next, 0, 1)?, 1);
        } else {
            assert_eq!(heap.record_set_alias(next, 0, current)?, 1);
        }
        assert_eq!(heap.record_seal(next)?, 1);
        if current != 0 {
            assert_eq!(heap.release(current)?, 1);
        }
        current = next;
    }
    assert_eq!(heap.live_roots()?, 1);
    assert_eq!(heap.retained_nodes()?, 1025);
    assert_eq!(heap.retained_fields()?, 1024);
    assert_eq!(heap.retained_arrays()?, 1024);
    assert_eq!(heap.release(current)?, 1);
    assert_eq!(heap.live_roots()?, 0);
    assert_eq!(heap.retained_nodes()?, 0);
    assert_eq!(heap.retained_fields()?, 0);
    assert_eq!(heap.retained_arrays()?, 0);
    heap.gc()?;
    assert_eq!(heap.retained_nodes()?, 0);
    Ok(())
}

#[test]
fn composite_churn_retains_versions_and_accounts_for_wide_fields() -> wasmtime::Result<()> {
    let mut heap = TestHeap::new()?;

    let mut snapshot = 0;
    let mut current = 0;
    for depth in 1..=32i32 {
        let next = heap.reserve()?;
        assert_eq!(heap.record_new(next, i64::from(depth), 0, 1, 1)?, 1);
        if depth % 8 == 0 {
            let child = heap.reserve()?;
            assert_eq!(heap.field_alias(child, next, 0)?, 0);
            assert_eq!(heap.release(child)?, 1);
        }
        if current == 0 {
            assert_eq!(heap.record_set_i32(next, 0, depth)?, 1);
        } else {
            assert_eq!(heap.record_set_alias(next, 0, current)?, 1);
        }
        assert_eq!(heap.record_seal(next)?, 1);
        if depth == 16 {
            snapshot = heap.reserve()?;
            assert_eq!(heap.alias(snapshot, next)?, 1);
        }
        if current != 0 {
            assert_eq!(heap.release(current)?, 1);
        }
        current = next;
        if depth % 8 == 0 {
            heap.gc()?;
        }
    }

    let mut walk = heap.reserve()?;
    assert_eq!(heap.alias(walk, current)?, 1);
    for expected in (1..=32i32).rev() {
        if expected == 1 {
            assert_eq!(heap.field_i32(walk, 0)?, 1);
        } else {
            let child = heap.reserve()?;
            assert_eq!(heap.field_alias(child, walk, 0)?, 1);
            assert_eq!(heap.release(walk)?, 1);
            walk = child;
        }
    }
    assert_eq!(heap.release(walk)?, 1);

    assert_eq!(heap.field_count(snapshot)?, 1);
    let snapshot_child = heap.reserve()?;
    assert_eq!(heap.field_alias(snapshot_child, snapshot, 0)?, 1);
    assert_eq!(heap.root_kind(snapshot)?, 2);
    assert_eq!(heap.release(snapshot_child)?, 1);
    assert_eq!(heap.release(snapshot)?, 1);
    assert_eq!(heap.release(current)?, 1);

    let wide = heap.reserve()?;
    assert_eq!(heap.record_new(wide, 10, 11, 12, 256)?, 1);
    for index in 0..256 {
        assert_eq!(heap.record_set_i32(wide, index, index - 128)?, 1);
    }
    assert_eq!(heap.record_seal(wide)?, 1);
    assert_eq!(heap.field_count(wide)?, 256);
    for index in 0..256 {
        assert_eq!(
            heap.field_i32(wide, index)?,
            i64::from((index - 128) as u32)
        );
        assert_eq!(heap.field_kind(wide, index)?, 1);
    }
    assert_eq!(heap.field_kind(wide, 256)?, -1);
    assert_eq!(heap.field_i32(wide, -1)?, -1);
    let out_dest = heap.reserve()?;
    assert_eq!(heap.field_alias(out_dest, wide, 256)?, 0);
    assert_eq!(heap.put(out_dest, 17)?, 1);
    assert_eq!(heap.read(out_dest)?, 17);
    assert_eq!(heap.release(out_dest)?, 1);
    assert_eq!(heap.release(wide)?, 1);
    assert_eq!(heap.live_roots()?, 0);
    assert_eq!(heap.retained_nodes()?, 0);
    assert_eq!(heap.retained_fields()?, 0);
    assert_eq!(heap.retained_arrays()?, 0);
    heap.gc()?;
    assert_eq!(heap.live_roots()?, 0);
    assert_eq!(heap.retained_nodes()?, 0);
    assert!(heap.allocated_nodes()? >= 32 + 256);
    assert!(heap.allocated_fields()? >= 32 + 256);
    assert!(heap.allocated_arrays()? >= 33);
    Ok(())
}

#[test]
fn composite_released_capacity_is_restored_after_scalar_and_field_churn() -> wasmtime::Result<()> {
    let mut heap = TestHeap::new()?;

    for value in 0..4097i32 {
        let handle = heap.reserve()?;
        assert_ne!(handle, 0);
        assert_eq!(heap.put(handle, value)?, 1);
        assert_eq!(heap.read(handle)?, i64::from(value as u32));
        assert_eq!(heap.release(handle)?, 1);
    }
    assert_eq!(heap.live_roots()?, 0);
    assert_eq!(heap.retained_nodes()?, 0);
    assert_eq!(heap.retained_fields()?, 0);
    assert_eq!(heap.retained_arrays()?, 0);

    for _ in 0..65 {
        let handle = heap.reserve()?;
        assert_eq!(heap.record_new(handle, 0, 0, 0, 256)?, 1);
        assert_eq!(heap.release(handle)?, 1);
    }
    assert_eq!(heap.live_roots()?, 0);
    assert_eq!(heap.retained_nodes()?, 0);
    assert_eq!(heap.retained_fields()?, 0);
    assert_eq!(heap.retained_arrays()?, 0);
    heap.gc()?;
    assert_eq!(heap.retained_nodes()?, 0);
    assert!(heap.allocated_nodes()? >= 4097);
    assert!(heap.allocated_fields()? >= 65 * 256);
    Ok(())
}

#[test]
fn composite_dag_measures_shared_records_edges_roots_and_rollback() -> wasmtime::Result<()> {
    let mut heap = TestHeap::new()?;

    // D0 leaf; D(n+1) = Pair(Dn, Dn) for depth 20.
    let d0 = heap.reserve()?;
    assert_eq!(heap.record_new(d0, 1, 0, 0, 2)?, 1);
    assert_eq!(heap.record_set_i32(d0, 0, 10)?, 1);
    assert_eq!(heap.record_set_i32(d0, 1, 11)?, 1);
    assert_eq!(heap.record_seal(d0)?, 1);
    let mut current = d0;
    let mut predecessor = 0;
    for depth in 1..=20i32 {
        if depth == 20 {
            predecessor = heap.reserve()?;
            assert_eq!(heap.alias(predecessor, current)?, 1);
        }
        let next = heap.reserve()?;
        assert_eq!(heap.record_new(next, 1, 0, 0, 2)?, 1);
        assert_eq!(heap.record_set_alias(next, 0, current)?, 1);
        assert_eq!(heap.record_set_alias(next, 1, current)?, 1);
        assert_eq!(heap.record_seal(next)?, 1);
        assert_eq!(heap.release(current)?, 1);
        current = next;
    }
    assert_eq!(heap.live_roots()?, 2);
    assert_eq!(heap.retained_arrays()?, 21);
    assert_eq!(heap.retained_fields()?, 42);
    assert_eq!(heap.retained_nodes()?, 23);

    let history = heap.reserve()?;
    assert_eq!(heap.alias(history, current)?, 1);
    assert_eq!(heap.live_roots()?, 3);

    // Traverse the old D20 to keep temporary roots to D0..D19 for shared
    // sibling reuse while editing one leaf.
    let mut old_path = Vec::new();
    let mut cursor = heap.reserve()?;
    assert_eq!(heap.field_alias(cursor, current, 0)?, 1);
    for _ in 0..20 {
        old_path.push(cursor);
        if old_path.len() < 20 {
            let next = heap.reserve()?;
            assert_eq!(heap.field_alias(next, cursor, 0)?, 1);
            cursor = next;
        }
    }
    old_path.reverse();
    assert_eq!(heap.field_i32(old_path[0], 0)?, 10);
    assert_eq!(heap.field_i32(old_path[0], 1)?, 11);
    assert_eq!(heap.live_roots()?, 23);

    let old_scalar = heap.reserve()?;
    assert_eq!(heap.field_alias(old_scalar, old_path[0], 0)?, 1);
    assert_eq!(heap.read(old_scalar)?, 10);
    let new_leaf = heap.reserve()?;
    assert_eq!(heap.record_new(new_leaf, 2, 0, 0, 2)?, 1);
    assert_eq!(heap.record_set_alias(new_leaf, 0, old_scalar)?, 1);
    assert_eq!(heap.record_set_i32(new_leaf, 1, 99)?, 1);
    assert_eq!(heap.record_seal(new_leaf)?, 1);
    assert_eq!(heap.release(old_scalar)?, 1);
    let mut new_current = new_leaf;
    let mut rebuild_peak_roots = heap.live_roots()?;
    for level in 1..=20usize {
        let next = heap.reserve()?;
        rebuild_peak_roots = rebuild_peak_roots.max(heap.live_roots()?);
        assert_eq!(heap.record_new(next, 2, 0, 0, 2)?, 1);
        assert_eq!(heap.record_set_alias(next, 0, new_current)?, 1);
        assert_eq!(heap.record_set_alias(next, 1, old_path[level - 1])?, 1);
        assert_eq!(heap.record_seal(next)?, 1);
        assert_eq!(heap.release(new_current)?, 1);
        new_current = next;
    }
    assert_eq!(rebuild_peak_roots, 25);
    assert_eq!(heap.live_roots()?, 24);
    assert_eq!(heap.retained_arrays()?, 42);
    assert_eq!(heap.retained_fields()?, 84);
    assert_eq!(heap.retained_nodes()?, 45);

    // Check edited leaf vs old leaf before releasing the temporary path.
    let mut leaf_cursor = heap.reserve()?;
    assert_eq!(heap.alias(leaf_cursor, new_current)?, 1);
    for _ in 0..20 {
        let next = heap.reserve()?;
        assert_eq!(heap.field_alias(next, leaf_cursor, 0)?, 1);
        assert_eq!(heap.release(leaf_cursor)?, 1);
        leaf_cursor = next;
    }
    assert_eq!(heap.field_i32(leaf_cursor, 0)?, 10);
    assert_eq!(heap.field_i32(leaf_cursor, 1)?, 99);
    assert_eq!(heap.release(leaf_cursor)?, 1);

    for root in old_path.drain(..) {
        assert_eq!(heap.release(root)?, 1);
    }
    assert_eq!(heap.live_roots()?, 4);
    assert_eq!(heap.retained_arrays()?, 42);
    assert_eq!(heap.retained_fields()?, 84);
    assert_eq!(heap.retained_nodes()?, 45);

    // 32-child array root sharing the edited D20.
    let wide = heap.reserve()?;
    assert_eq!(heap.record_new(wide, 2, 0, 0, 32)?, 1);
    for index in 0..32 {
        assert_eq!(heap.record_set_alias(wide, index, new_current)?, 1);
    }
    assert_eq!(heap.record_seal(wide)?, 1);
    assert_eq!(heap.field_count(wide)?, 32);
    assert_eq!(heap.retained_arrays()?, 43);
    assert_eq!(heap.retained_fields()?, 116);
    assert_eq!(heap.retained_nodes()?, 46);
    assert_eq!(heap.release(wide)?, 1);
    assert_eq!(heap.live_roots()?, 4);
    assert_eq!(heap.retained_arrays()?, 42);
    assert_eq!(heap.retained_fields()?, 84);
    assert_eq!(heap.retained_nodes()?, 45);

    // Generation tags stay on their defining values and old aliases retain
    // the shared predecessor identity after the new version is built.
    assert_eq!(heap.tag_word_valid(history, 0)?, 1);
    assert_eq!(heap.tag_word(history, 0)?, 1);
    assert_eq!(heap.tag_word_valid(new_current, 0)?, 1);
    assert_eq!(heap.tag_word(new_current, 0)?, 2);
    assert_eq!(heap.tag_word_valid(predecessor, 0)?, 1);
    assert_eq!(heap.tag_word(predecessor, 0)?, 1);
    let sibling = heap.reserve()?;
    assert_eq!(heap.field_alias(sibling, new_current, 1)?, 1);
    assert_eq!(heap.same(sibling, predecessor)?, 1);
    assert_eq!(heap.release(sibling)?, 1);

    let baseline_live = heap.live_roots()?;
    let baseline_nodes = heap.retained_nodes()?;
    let baseline_fields = heap.retained_fields()?;
    let baseline_arrays = heap.retained_arrays()?;

    // Budget failure: the 8193-field builder is rejected before any field
    // array exists and leaves the reserved root reusable and prior graph whole.
    let failed = heap.reserve()?;
    assert_eq!(heap.record_new(failed, 2, 0, 0, 8193)?, 0);
    assert_eq!(heap.root_kind(failed)?, 0);
    assert_eq!(heap.release(failed)?, 1);
    assert_eq!(heap.live_roots()?, baseline_live);
    assert_eq!(heap.retained_nodes()?, baseline_nodes);
    assert_eq!(heap.retained_fields()?, baseline_fields);
    assert_eq!(heap.retained_arrays()?, baseline_arrays);

    // Cancellation before publish: abandon a partially filled builder and
    // verify no charge or visible value remains.
    let cancelled = heap.reserve()?;
    assert_eq!(heap.record_new(cancelled, 2, 0, 0, 32)?, 1);
    assert_eq!(heap.record_set_alias(cancelled, 0, new_current)?, 1);
    assert_eq!(heap.record_set_i32(cancelled, 1, 5)?, 1);
    assert_eq!(heap.record_set_i32(cancelled, 2, 6)?, 1);
    assert_eq!(heap.root_kind(cancelled)?, 4);
    assert_eq!(heap.field_count(cancelled)?, -1);
    assert_eq!(heap.retained_nodes()?, baseline_nodes + 3);
    assert_eq!(heap.retained_fields()?, baseline_fields + 32);
    assert_eq!(heap.retained_arrays()?, baseline_arrays + 1);
    assert_eq!(heap.release(cancelled)?, 1);
    assert_eq!(heap.live_roots()?, baseline_live);
    assert_eq!(heap.retained_nodes()?, baseline_nodes);
    assert_eq!(heap.retained_fields()?, baseline_fields);
    assert_eq!(heap.retained_arrays()?, baseline_arrays);

    // Releasing the old version root keeps it through history alias, then
    // releasing history removes only that old version; predecessor and the
    // shared old subtrees remain for the current version.
    assert_eq!(heap.release(current)?, 1);
    assert_eq!(heap.live_roots()?, 3);
    assert_eq!(heap.field_count(history)?, 2);
    assert_eq!(heap.retained_arrays()?, 42);
    assert_eq!(heap.release(history)?, 1);
    assert_eq!(heap.live_roots()?, 2);
    assert_eq!(heap.retained_arrays()?, 41);
    assert_eq!(heap.retained_fields()?, 82);
    assert_eq!(heap.retained_nodes()?, 44);
    let after = heap.reserve()?;
    assert_eq!(heap.field_alias(after, new_current, 1)?, 1);
    assert_eq!(heap.same(after, predecessor)?, 1);
    assert_eq!(heap.release(after)?, 1);

    assert_eq!(heap.release(new_current)?, 1);
    assert_eq!(heap.live_roots()?, 1);
    assert_eq!(heap.field_count(predecessor)?, 2);
    assert_eq!(heap.retained_arrays()?, 20);
    assert_eq!(heap.retained_fields()?, 40);
    assert_eq!(heap.retained_nodes()?, 22);
    assert_eq!(heap.release(predecessor)?, 1);
    assert_eq!(heap.live_roots()?, 0);
    assert_eq!(heap.retained_nodes()?, 0);
    assert_eq!(heap.retained_fields()?, 0);
    assert_eq!(heap.retained_arrays()?, 0);
    heap.gc()?;
    assert_eq!(heap.retained_nodes()?, 0);
    Ok(())
}

#[test]
fn composite_retained_budget_blocks_before_allocation_and_refunds() -> wasmtime::Result<()> {
    let mut heap = TestHeap::new()?;
    assert_eq!(heap.set_retained_limit(200)?, 1);

    let root = heap.reserve()?;
    assert_eq!(heap.retained_bytes()?, 64);
    assert_eq!(heap.set_retained_limit(0)?, 0);
    assert_eq!(heap.record_new(root, 1, 2, 3, 2)?, 1);
    assert_eq!(heap.retained_bytes()?, 96);
    assert_eq!(heap.record_set_i32(root, 0, 42)?, 1);
    assert_eq!(heap.retained_bytes()?, 160);
    // The second scalar node would exceed the live graph budget before any
    // allocation or field mutation; the builder remains recoverable.
    assert_eq!(heap.record_set_i32(root, 1, 43)?, 2);
    assert_eq!(heap.retained_bytes()?, 160);
    assert_eq!(heap.record_seal(root)?, 0);
    assert_eq!(heap.set_retained_limit(160)?, 1);
    assert_eq!(heap.set_retained_limit(159)?, 0);
    assert_eq!(heap.record_set_unit(root, 1)?, 1);
    assert_eq!(heap.record_seal(root)?, 1);
    assert_eq!(heap.field_i32(root, 0)?, 42);
    assert_eq!(heap.field_kind(root, 1)?, 3);
    assert_eq!(heap.release(root)?, 1);
    assert_eq!(heap.retained_bytes()?, 0);

    // Exhaustion does not consume a slot, and release refunds capacity.
    assert_eq!(heap.set_retained_limit(0)?, 1);
    assert_eq!(heap.reserve()?, 0);
    assert_eq!(heap.live_roots()?, 0);
    assert_eq!(heap.set_retained_limit(400)?, 1);
    let child = heap.reserve()?;
    assert_eq!(heap.record_new(child, 1, 0, 0, 2)?, 1);
    assert_eq!(heap.record_set_i32(child, 0, 7)?, 1);
    assert_eq!(heap.record_set_i32(child, 1, 8)?, 1);
    assert_eq!(heap.record_seal(child)?, 1);
    assert_eq!(heap.retained_bytes()?, 224);
    let parent = heap.reserve()?;
    assert_eq!(heap.record_new(parent, 2, 0, 0, 2)?, 1);
    assert_eq!(heap.record_set_alias(parent, 0, child)?, 1);
    assert_eq!(heap.record_set_alias(parent, 1, child)?, 1);
    assert_eq!(heap.record_seal(parent)?, 1);
    assert_eq!(heap.retained_bytes()?, 320);
    assert_eq!(heap.release(child)?, 1);
    assert_eq!(heap.retained_bytes()?, 320);
    assert_eq!(heap.release(parent)?, 1);
    assert_eq!(heap.retained_bytes()?, 0);
    assert_eq!(heap.live_roots()?, 0);
    let again = heap.reserve()?;
    assert_eq!(heap.retained_bytes()?, 64);
    assert_eq!(heap.set_retained_limit(64)?, 1);
    assert_eq!(heap.record_new(again, 1, 2, 3, 1)?, 2);
    assert_eq!(heap.retained_bytes()?, 64);
    assert_eq!(heap.release(again)?, 1);
    assert_eq!(heap.retained_bytes()?, 0);
    Ok(())
}

struct Probe {
    client: Client,
    stdin: byte_stream::Client,
    stdout: byte_stream::Client,
    events: VecDeque<Event>,
}

impl Probe {
    async fn send(&mut self) -> capnp::Result<()> {
        while let Some(frame) = self.client.next_write().unwrap() {
            for part in frame.chunks(13) {
                let mut write = self.stdin.write_request();
                write.get().set_data(part);
                write.send().promise.await?;
            }
        }
        Ok(())
    }
    async fn recv(&mut self) -> capnp::Result<Event> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return Ok(event);
            }
            let mut read = self.stdout.read_request();
            read.get().set_max_bytes(7);
            let reply = read.send().promise.await?;
            let mut bytes = reply.get()?.get_data()?;
            assert!(!bytes.is_empty(), "unexpected EOF");
            while !bytes.is_empty() {
                let before = bytes.len();
                if let Some(event) = self.client.receive(&mut bytes).unwrap() {
                    self.events.push_back(event);
                }
                assert!(bytes.len() < before);
            }
        }
    }
    async fn exchange(&mut self) -> capnp::Result<()> {
        self.send().await?;
        assert!(matches!(self.recv().await?, Event::Ready));
        let mut draft = 0;
        for (i, (text, expected)) in [
            ("let x = 21", Some("21")),
            ("let saved = x", Some("21")),
            ("let add n = x + n", Some("<fun>")),
            ("let old = add", Some("<fun>")),
            ("let x = 99", Some("99")),
            ("let add n = n * 2", Some("<fun>")),
            ("let x = x + ()", None),
            ("old saved", Some("42")),
            ("let old = add", Some("<fun>")),
            ("let y = 8", Some("8")),
            ("saved + x", Some("120")),
        ]
        .into_iter()
        .enumerate()
        {
            let ticket = i as u32 + 1;
            self.client
                .request(Action::Edit {
                    range: 0..draft,
                    text,
                })
                .unwrap();
            self.send().await?;
            assert_eq!(self.recv().await?, Event::Draft(Change::Applied));
            self.client.request(Action::Enter(text.len())).unwrap();
            self.send().await?;
            assert_eq!(self.recv().await?, Event::Pending(ticket));
            let outcome = if expected.is_some() {
                Outcome::Consumed
            } else {
                Outcome::Rejected
            };
            assert_eq!(self.recv().await?, Event::Finished(ticket, outcome));
            let display = self.client.take_display().unwrap().text;
            if let Some(result) = expected {
                assert!(
                    display.ends_with(&format!(" = {result}")),
                    "{text}: {display}"
                );
                draft = 0;
            } else {
                assert!(display.contains("error:"), "{display}");
                draft = text.len();
            }
        }
        self.client.request(Action::Eof(0)).unwrap();
        self.send().await?;
        assert!(matches!(self.recv().await?, Event::Closed));
        assert!(self.events.is_empty());
        self.stdin.close_request().send().promise.await?;
        assert!(pipes::collect(self.stdout.clone()).await?.is_empty());
        self.client.eof().unwrap();
        Ok(())
    }
}

pub(super) async fn persistent_cell(runtime: &runtime::Client) -> anyhow::Result<()> {
    let image = super::load(runtime, "shell").await?;
    let (_, epoch) = tokio::sync::watch::channel(authority::Epoch::zero());
    let mut spawn = image.spawn_request();
    spawn
        .get()
        .set_membrane(authority::membrane_client(epoch, b"shell"));
    spawn.get().set_pipe_stderr(true);
    let child = spawn.send().promise.await?.get()?.get_process()?;
    let mut probe = Probe {
        client: Client::new(NonZeroU64::new(1).unwrap(), PasteFraming::Reliable),
        stdin: child.stdin_request().send().pipeline.get_stream(),
        stdout: child.stdout_request().send().pipeline.get_stream(),
        events: VecDeque::new(),
    };
    let stderr = child.stderr_request().send().pipeline.get_stream();
    let ((), errors, waited) = tokio::try_join!(
        probe.exchange(),
        pipes::collect(stderr),
        child.wait_request().send().promise
    )?;
    let code = waited.get()?.get_exit_code();
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&errors));
    assert!(errors.is_empty());
    Ok(())
}

#[test]
fn composite_numeric_storage_preserves_raw_bits_kind_and_validity() -> wasmtime::Result<()> {
    let mut heap = TestHeap::new()?;
    let root = heap.reserve()?;
    assert_eq!(heap.put_numeric(root, 1, 0x100, 1)?, 1);
    assert_eq!(heap.read_numeric_kind(root)?, 1);
    assert_eq!(heap.read_numeric_bits(root)?, 0x100);
    assert_eq!(heap.read_numeric_valid(root)?, 1);
    // Legacy i32 read rejects a different logical kind.
    assert_eq!(heap.read(root)?, -1);
    assert_eq!(heap.release(root)?, 1);

    let source = heap.reserve()?;
    assert_eq!(heap.put_numeric(source, 7, -1, 1)?, 1);
    let alias = heap.reserve()?;
    assert_eq!(heap.alias(alias, source)?, 1);
    assert_eq!(heap.read_numeric_kind(alias)?, 7);
    assert_eq!(heap.read_numeric_bits(alias)?, -1);
    assert_eq!(heap.read_numeric_valid(alias)?, 1);
    assert_eq!(heap.release(source)?, 1);
    assert_eq!(heap.read_numeric_kind(alias)?, 7);
    assert_eq!(heap.read_numeric_bits(alias)?, -1);
    assert_eq!(heap.read_numeric_valid(alias)?, 1);
    assert_eq!(heap.release(alias)?, 1);

    let invalid = heap.reserve()?;
    assert_eq!(heap.put_numeric(invalid, 6, 0x7fc0_0001, 0)?, 1);
    assert_eq!(heap.read_numeric_kind(invalid)?, 6);
    assert_eq!(heap.read_numeric_bits(invalid)?, 0x7fc0_0001);
    assert_eq!(heap.read_numeric_valid(invalid)?, 0);
    assert_eq!(heap.release(invalid)?, 1);

    let rejected = heap.reserve()?;
    assert_eq!(heap.put_numeric(rejected, 0, 0, 1)?, 0);
    assert_eq!(heap.put_numeric(rejected, 8, 0, 1)?, 0);
    assert_eq!(heap.put_numeric(rejected, 1, 0, 2)?, 0);
    assert_eq!(heap.put_numeric(rejected, 2, 0xffff_ffff, 1)?, 1);
    assert_eq!(heap.read_numeric_kind(rejected)?, 2);
    assert_eq!(heap.read_numeric_bits(rejected)?, 0xffff_ffff);
    assert_eq!(heap.read_numeric_valid(rejected)?, 1);
    assert_eq!(heap.put_numeric(rejected, 2, 0, 1)?, 0);
    assert_eq!(heap.release(rejected)?, 1);

    let legacy = heap.reserve()?;
    assert_eq!(heap.put(legacy, -1)?, 1);
    assert_eq!(heap.read_numeric_kind(legacy)?, 2);
    assert_eq!(heap.read_numeric_bits(legacy)?, 0xffff_ffff);
    assert_eq!(heap.read_numeric_valid(legacy)?, 1);
    assert_eq!(heap.read(legacy)?, 0xffff_ffff);
    assert_eq!(heap.release(legacy)?, 1);

    // Legacy i32 readers reject high bits while typed accessors preserve them.
    let malformed = heap.reserve()?;
    assert_eq!(heap.put_numeric(malformed, 2, 0x1_0000_0005, 1)?, 1);
    assert_eq!(heap.read(malformed)?, -1);
    assert_eq!(heap.read_numeric_kind(malformed)?, 2);
    assert_eq!(heap.read_numeric_bits(malformed)?, 0x1_0000_0005);
    assert_eq!(heap.read_numeric_valid(malformed)?, 1);
    assert_eq!(heap.release(malformed)?, 1);

    let parent = heap.reserve()?;
    assert_eq!(heap.record_new(parent, 1, 2, 3, 2)?, 1);
    assert_eq!(heap.record_set_numeric(parent, 0, 5, -1, 1)?, 1);
    assert_eq!(heap.record_set_numeric(parent, 1, 6, 0x8000_0000, 0)?, 1);
    assert_eq!(heap.record_seal(parent)?, 1);
    assert_eq!(heap.field_kind(parent, 0)?, 1);
    assert_eq!(heap.field_numeric_kind(parent, 0)?, 5);
    assert_eq!(heap.field_numeric_bits(parent, 0)?, -1);
    assert_eq!(heap.field_numeric_valid(parent, 0)?, 1);
    assert_eq!(heap.field_numeric_kind(parent, 1)?, 6);
    assert_eq!(heap.field_numeric_bits(parent, 1)?, 0x8000_0000);
    assert_eq!(heap.field_numeric_valid(parent, 1)?, 0);
    // Legacy field i32 rejects a non-i32 logical kind.
    assert_eq!(heap.field_i32(parent, 0)?, -1);

    let malformed_parent = heap.reserve()?;
    assert_eq!(heap.record_new(malformed_parent, 1, 2, 3, 1)?, 1);
    assert_eq!(
        heap.record_set_numeric(malformed_parent, 0, 2, 0x1_0000_0005, 1)?,
        1
    );
    assert_eq!(heap.record_seal(malformed_parent)?, 1);
    assert_eq!(heap.field_i32(malformed_parent, 0)?, -1);
    assert_eq!(heap.field_numeric_kind(malformed_parent, 0)?, 2);
    assert_eq!(heap.field_numeric_bits(malformed_parent, 0)?, 0x1_0000_0005);
    assert_eq!(heap.field_numeric_valid(malformed_parent, 0)?, 1);
    assert_eq!(heap.release(malformed_parent)?, 1);

    let projected = heap.reserve()?;
    assert_eq!(heap.field_alias(projected, parent, 0)?, 1);
    assert_eq!(heap.read_numeric_kind(projected)?, 5);
    assert_eq!(heap.read_numeric_bits(projected)?, -1);
    assert_eq!(heap.read_numeric_valid(projected)?, 1);
    assert_eq!(heap.release(projected)?, 1);
    assert_eq!(heap.release(parent)?, 1);
    assert_eq!(heap.live_roots()?, 0);
    assert_eq!(heap.retained_nodes()?, 0);
    assert_eq!(heap.retained_fields()?, 0);
    assert_eq!(heap.retained_arrays()?, 0);
    Ok(())
}
