//! Each named value owns one root slot. Reservation precedes evaluation.
//! Dropping a reservation or a published root releases exactly that slot.
//! Composite roots are immutable after sealing; builders live only in the
//! reserved root and are abandoned with it.

use glia_frontend::numeric::{IntegerKind, NumericKind, NumericValue};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RootKind {
    Empty,
    Scalar,
    Record,
    Unit,
    Building,
}

impl RootKind {
    #[cfg(target_arch = "wasm32")]
    fn from_i32(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::Empty),
            1 => Some(Self::Scalar),
            2 => Some(Self::Record),
            3 => Some(Self::Unit),
            4 => Some(Self::Building),
            _ => None,
        }
    }
}

/// Result of a protocol write that can also be refused by retained budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WriteError {
    Invalid,
    Storage,
}

/// Storage-only scalar metadata. Raw bits are preserved without normalization,
/// independent of validity and logical numeric kind.
#[allow(
    dead_code,
    reason = "typed scalar storage prerequisite pending plan admission; exercised by helper and native tests"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NumericSlot {
    pub kind: NumericKind,
    pub bits: u64,
    pub valid: bool,
}

#[allow(
    dead_code,
    reason = "typed scalar storage prerequisite pending plan admission; exercised by helper and native tests"
)]
impl NumericSlot {
    /// Decode storage through the shared compiler contract: exact expected
    /// kind, independent validity and logical-width high-bit rejection.
    pub(super) fn decode(self, expected: NumericKind) -> Option<NumericValue> {
        NumericValue::from_storage(expected, self.valid.then_some(self.kind), self.bits)
    }
}

#[allow(
    dead_code,
    reason = "typed scalar storage prerequisite pending plan admission; exercised by helper and native tests"
)]
fn numeric_kind_code(kind: NumericKind) -> i32 {
    match kind {
        NumericKind::Integer(IntegerKind::U8) => 1,
        NumericKind::Integer(IntegerKind::I32) => 2,
        NumericKind::Integer(IntegerKind::U32) => 3,
        NumericKind::Integer(IntegerKind::I64) => 4,
        NumericKind::Integer(IntegerKind::U64) => 5,
        NumericKind::F32 => 6,
        NumericKind::F64 => 7,
    }
}

#[allow(
    dead_code,
    reason = "typed scalar storage prerequisite pending plan admission; exercised by helper and native tests"
)]
fn numeric_kind_from_code(code: i32) -> Option<NumericKind> {
    Some(match code {
        1 => NumericKind::Integer(IntegerKind::U8),
        2 => NumericKind::Integer(IntegerKind::I32),
        3 => NumericKind::Integer(IntegerKind::U32),
        4 => NumericKind::Integer(IntegerKind::I64),
        5 => NumericKind::Integer(IntegerKind::U64),
        6 => NumericKind::F32,
        7 => NumericKind::F64,
        _ => return None,
    })
}

#[cfg(target_arch = "wasm32")]
mod storage {
    use super::RootKind;

    #[link(wasm_import_module = "glia-private")]
    unsafe extern "C" {
        fn reserve() -> u64;
        fn put(dest: u64, bits: i32) -> i32;
        fn put_numeric(dest: u64, kind: i32, bits: i64, valid: i32) -> i32;
        fn alias(dest: u64, src: u64) -> i32;
        fn read(src: u64) -> i64;
        fn read_numeric_kind(src: u64) -> i32;
        fn read_numeric_bits(src: u64) -> i64;
        fn read_numeric_valid(src: u64) -> i32;
        fn release(root: u64) -> i32;
        fn root_kind(root: u64) -> i32;
        fn record_new(dest: u64, tag0: i64, tag1: i64, tag2: i64, arity: i32) -> i32;
        fn record_set_i32(dest: u64, index: i32, value: i32) -> i32;
        fn record_set_numeric(dest: u64, index: i32, kind: i32, bits: i64, valid: i32) -> i32;
        fn record_set_unit(dest: u64, index: i32) -> i32;
        fn record_set_alias(dest: u64, index: i32, src: u64) -> i32;
        fn record_seal(dest: u64) -> i32;
        fn field_count(root: u64) -> i32;
        fn field_kind(root: u64, index: i32) -> i32;
        fn field_i32(root: u64, index: i32) -> i64;
        fn field_numeric_kind(root: u64, index: i32) -> i32;
        fn field_numeric_bits(root: u64, index: i32) -> i64;
        fn field_numeric_valid(root: u64, index: i32) -> i32;
        fn field_alias(dest: u64, root: u64, index: i32) -> i32;
        fn tag_word_valid(root: u64, word: i32) -> i32;
        fn tag_word(root: u64, word: i32) -> i64;
        fn same(left: u64, right: u64) -> i32;
    }

    pub(crate) struct Root(u64);

    // SAFETY: the statically linked library accepts scalar arguments only.
    // It checks bounds and generation before every access. Zero is invalid.
    impl Root {
        pub(crate) fn reserve() -> Option<Self> {
            let token = unsafe { reserve() };
            (token != 0).then(|| Self(token))
        }

        pub(crate) fn initialize(&mut self, n: i32, source: Option<&Self>) -> bool {
            unsafe {
                match source {
                    Some(src) => alias(self.0, src.0) == 1,
                    None => put(self.0, n) == 1,
                }
            }
        }

        pub(crate) fn read(&self) -> Option<i32> {
            u32::try_from(unsafe { read(self.0) })
                .ok()
                .map(|n| n as i32)
        }

        #[allow(
            dead_code,
            reason = "typed scalar storage prerequisite pending plan admission; exercised by helper and native tests"
        )]
        pub(crate) fn numeric(&self) -> Option<super::NumericSlot> {
            let kind = super::numeric_kind_from_code(unsafe { read_numeric_kind(self.0) })?;
            let bits = unsafe { read_numeric_bits(self.0) } as u64;
            let valid = unsafe { read_numeric_valid(self.0) } == 1;
            Some(super::NumericSlot { kind, bits, valid })
        }

        #[allow(
            dead_code,
            reason = "typed scalar storage prerequisite pending plan admission; exercised by helper and native tests"
        )]
        pub(crate) fn set_numeric(
            &mut self,
            kind: glia_frontend::numeric::NumericKind,
            bits: u64,
            valid: bool,
        ) -> Result<(), super::WriteError> {
            match unsafe {
                put_numeric(
                    self.0,
                    super::numeric_kind_code(kind),
                    bits as i64,
                    i32::from(valid),
                )
            } {
                1 => Ok(()),
                _ => Err(super::WriteError::Invalid),
            }
        }

        #[allow(
            dead_code,
            reason = "typed scalar storage prerequisite pending plan admission; exercised by helper and native tests"
        )]
        pub(crate) fn set_numeric_field(
            &mut self,
            index: usize,
            kind: glia_frontend::numeric::NumericKind,
            bits: u64,
            valid: bool,
        ) -> Result<(), super::WriteError> {
            let Ok(index) = i32::try_from(index) else {
                return Err(super::WriteError::Invalid);
            };
            match unsafe {
                record_set_numeric(
                    self.0,
                    index,
                    super::numeric_kind_code(kind),
                    bits as i64,
                    i32::from(valid),
                )
            } {
                1 => Ok(()),
                2 => Err(super::WriteError::Storage),
                _ => Err(super::WriteError::Invalid),
            }
        }

        pub(crate) fn kind(&self) -> Option<RootKind> {
            RootKind::from_i32(unsafe { root_kind(self.0) })
        }

        pub(crate) fn record(
            &mut self,
            tags: [i64; 3],
            arity: usize,
        ) -> Result<(), super::WriteError> {
            let Ok(arity) = i32::try_from(arity) else {
                return Err(super::WriteError::Invalid);
            };
            match unsafe { record_new(self.0, tags[0], tags[1], tags[2], arity) } {
                1 => Ok(()),
                2 => Err(super::WriteError::Storage),
                _ => Err(super::WriteError::Invalid),
            }
        }

        pub(crate) fn set_i32(
            &mut self,
            index: usize,
            value: i32,
        ) -> Result<(), super::WriteError> {
            let Ok(index) = i32::try_from(index) else {
                return Err(super::WriteError::Invalid);
            };
            match unsafe { record_set_i32(self.0, index, value) } {
                1 => Ok(()),
                2 => Err(super::WriteError::Storage),
                _ => Err(super::WriteError::Invalid),
            }
        }

        pub(crate) fn set_unit(&mut self, index: usize) -> bool {
            let Ok(index) = i32::try_from(index) else {
                return false;
            };
            unsafe { record_set_unit(self.0, index) == 1 }
        }

        pub(crate) fn set_alias(
            &mut self,
            index: usize,
            source: &Self,
        ) -> Result<(), super::WriteError> {
            let Ok(index) = i32::try_from(index) else {
                return Err(super::WriteError::Invalid);
            };
            if unsafe { record_set_alias(self.0, index, source.0) == 1 } {
                Ok(())
            } else {
                Err(super::WriteError::Invalid)
            }
        }

        pub(crate) fn seal(&mut self) -> Result<(), super::WriteError> {
            if unsafe { record_seal(self.0) == 1 } {
                Ok(())
            } else {
                Err(super::WriteError::Invalid)
            }
        }

        pub(crate) fn field_count(&self) -> Option<usize> {
            usize::try_from(unsafe { field_count(self.0) }).ok()
        }

        pub(crate) fn field_kind(&self, index: usize) -> Option<RootKind> {
            let index = i32::try_from(index).ok()?;
            RootKind::from_i32(unsafe { field_kind(self.0, index) })
        }

        pub(crate) fn field_i32(&self, index: usize) -> Option<i32> {
            let index = i32::try_from(index).ok()?;
            u32::try_from(unsafe { field_i32(self.0, index) })
                .ok()
                .map(|n| n as i32)
        }

        #[allow(
            dead_code,
            reason = "typed scalar storage prerequisite pending plan admission; exercised by helper and native tests"
        )]
        pub(crate) fn field_numeric(&self, index: usize) -> Option<super::NumericSlot> {
            let index = i32::try_from(index).ok()?;
            let kind = super::numeric_kind_from_code(unsafe { field_numeric_kind(self.0, index) })?;
            let bits = unsafe { field_numeric_bits(self.0, index) } as u64;
            let valid = unsafe { field_numeric_valid(self.0, index) } == 1;
            Some(super::NumericSlot { kind, bits, valid })
        }

        pub(crate) fn project(&self, index: usize, dest: &mut Self) -> bool {
            let Ok(index) = i32::try_from(index) else {
                return false;
            };
            unsafe { field_alias(dest.0, self.0, index) == 1 }
        }

        pub(crate) fn tag(&self, word: usize) -> Option<i64> {
            let word = i32::try_from(word).ok()?;
            if unsafe { tag_word_valid(self.0, word) } != 1 {
                return None;
            }
            Some(unsafe { tag_word(self.0, word) })
        }

        pub(crate) fn same(&self, other: &Self) -> Option<bool> {
            match unsafe { same(self.0, other.0) } {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            }
        }

        pub(crate) fn alias_from(&mut self, source: &Self) -> bool {
            unsafe { alias(self.0, source.0) == 1 }
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let released = unsafe { release(self.0) };
            debug_assert_eq!(released, 1);
        }
    }
}

// Native protocol tests have no component instance. Use the same ownership
// contract for immediate payloads and composite graphs. Root reservation is
// allocation-free so the frontend allocation-fault protocol stays valid; only
// composite construction allocates a shared record.
// Native protocol tests have no component instance. Composite graphs share
// `Arc` records with the same weighted retained-byte accounting as WasmGC.
// Scalar roots copy their `i32` bits and keep their own reservation/field
// charge, so a scalar alias or projection can temporarily retain a second
// 64-byte charge while WasmGC shares one node. This test-only emulation is
// conservative and refunds each copy independently; exact node-sharing and
// budget boundary behavior is exercised against the authoritative WasmGC
// helper in `tests/glia/shell_heap.rs`.
#[cfg(not(target_arch = "wasm32"))]
mod storage {
    use super::{NumericSlot, RootKind, WriteError};
    use glia_frontend::numeric::{IntegerKind, NumericKind};
    use std::cell::Cell;
    use std::sync::Arc;

    const NODE_BYTES: usize = 64;
    const ARRAY_BYTES: usize = 16;
    const FIELD_BYTES: usize = 8;

    thread_local! {
        static RETAINED: Cell<usize> = const { Cell::new(0) };
        static LIMIT: Cell<usize> = const { Cell::new(8 << 20) };
    }

    #[cfg(test)]
    thread_local! {
        static LIVE: Cell<usize> = const { Cell::new(0) };
    }

    fn try_charge(bytes: usize) -> bool {
        RETAINED.with(|retained| {
            let current = retained.get();
            let Some(next) = current.checked_add(bytes) else {
                return false;
            };
            if next > LIMIT.with(Cell::get) {
                return false;
            }
            retained.set(next);
            true
        })
    }

    fn refund(bytes: usize) {
        RETAINED.with(|retained| retained.set(retained.get().saturating_sub(bytes)));
    }

    #[derive(Clone)]
    enum NativeField {
        Scalar {
            bits: u64,
            kind: NumericKind,
            valid: bool,
            charged: bool,
        },
        Unit,
        Record(Arc<NativeRecord>),
    }

    struct NativeRecord {
        tags: [i64; 3],
        fields: Vec<NativeField>,
    }

    impl Drop for NativeRecord {
        fn drop(&mut self) {
            let scalars = self
                .fields
                .iter()
                .filter(|field| matches!(field, NativeField::Scalar { charged: true, .. }))
                .count();
            refund(
                NODE_BYTES
                    .saturating_add(ARRAY_BYTES)
                    .saturating_add(FIELD_BYTES.saturating_mul(self.fields.len()))
                    .saturating_add(NODE_BYTES.saturating_mul(scalars)),
            );
        }
    }

    enum Kind {
        Empty,
        Scalar {
            bits: u64,
            kind: NumericKind,
            valid: bool,
        },
        Unit,
        Record(Arc<NativeRecord>),
        Building {
            tags: [i64; 3],
            fields: Vec<Option<NativeField>>,
        },
    }

    fn legacy_scalar(n: i32) -> Kind {
        Kind::Scalar {
            bits: u64::from(n as u32),
            kind: NumericKind::Integer(IntegerKind::I32),
            valid: true,
        }
    }

    pub(crate) struct Root {
        kind: Kind,
    }

    impl Root {
        pub(crate) fn reserve() -> Option<Self> {
            if !try_charge(NODE_BYTES) {
                return None;
            }
            #[cfg(test)]
            LIVE.with(|live| live.set(live.get() + 1));
            Some(Self { kind: Kind::Empty })
        }

        pub(crate) fn initialize(&mut self, n: i32, source: Option<&Self>) -> bool {
            match source {
                Some(source) => self.alias_from(source),
                None => self.put(n),
            }
        }

        fn put(&mut self, n: i32) -> bool {
            if !matches!(self.kind, Kind::Empty) {
                return false;
            }
            self.kind = legacy_scalar(n);
            true
        }

        pub(crate) fn read(&self) -> Option<i32> {
            match &self.kind {
                Kind::Scalar { bits, kind, valid }
                    if *kind == NumericKind::Integer(IntegerKind::I32) && *valid =>
                {
                    u32::try_from(*bits).ok().map(|bits| bits as i32)
                }
                _ => None,
            }
        }

        #[allow(
            dead_code,
            reason = "typed scalar storage prerequisite pending plan admission; exercised by helper and native tests"
        )]
        pub(crate) fn numeric(&self) -> Option<NumericSlot> {
            match &self.kind {
                Kind::Scalar { bits, kind, valid } => Some(NumericSlot {
                    kind: *kind,
                    bits: *bits,
                    valid: *valid,
                }),
                _ => None,
            }
        }

        #[allow(
            dead_code,
            reason = "typed scalar storage prerequisite pending plan admission; exercised by helper and native tests"
        )]
        pub(crate) fn set_numeric(
            &mut self,
            kind: NumericKind,
            bits: u64,
            valid: bool,
        ) -> Result<(), WriteError> {
            if !matches!(self.kind, Kind::Empty) {
                return Err(WriteError::Invalid);
            }
            self.kind = Kind::Scalar { bits, kind, valid };
            Ok(())
        }

        pub(crate) fn kind(&self) -> Option<RootKind> {
            Some(match self.kind {
                Kind::Empty => RootKind::Empty,
                Kind::Scalar { .. } => RootKind::Scalar,
                Kind::Unit => RootKind::Unit,
                Kind::Record(_) => RootKind::Record,
                Kind::Building { .. } => RootKind::Building,
            })
        }

        pub(crate) fn record(&mut self, tags: [i64; 3], arity: usize) -> Result<(), WriteError> {
            if arity > 8192 || !matches!(self.kind, Kind::Empty) {
                return Err(WriteError::Invalid);
            }
            let fields_bytes = FIELD_BYTES
                .checked_mul(arity)
                .and_then(|bytes| bytes.checked_add(ARRAY_BYTES))
                .ok_or(WriteError::Invalid)?;
            if !try_charge(fields_bytes) {
                return Err(WriteError::Storage);
            }
            let mut fields = Vec::new();
            if fields.try_reserve_exact(arity).is_err() {
                refund(fields_bytes);
                return Err(WriteError::Storage);
            }
            fields.resize_with(arity, || None);
            self.kind = Kind::Building { tags, fields };
            Ok(())
        }

        pub(crate) fn set_i32(&mut self, index: usize, value: i32) -> Result<(), WriteError> {
            let valid = match &self.kind {
                Kind::Building { fields, .. } => fields.get(index).is_some_and(Option::is_none),
                _ => false,
            };
            if !valid {
                return Err(WriteError::Invalid);
            }
            if !try_charge(NODE_BYTES) {
                return Err(WriteError::Storage);
            }
            let field = NativeField::Scalar {
                bits: u64::from(value as u32),
                kind: NumericKind::Integer(IntegerKind::I32),
                valid: true,
                charged: true,
            };
            if self.set_field(index, field) {
                Ok(())
            } else {
                refund(NODE_BYTES);
                Err(WriteError::Invalid)
            }
        }

        #[allow(
            dead_code,
            reason = "typed scalar storage prerequisite pending plan admission; exercised by helper and native tests"
        )]
        pub(crate) fn set_numeric_field(
            &mut self,
            index: usize,
            kind: NumericKind,
            bits: u64,
            valid: bool,
        ) -> Result<(), WriteError> {
            let valid_slot = match &self.kind {
                Kind::Building { fields, .. } => fields.get(index).is_some_and(Option::is_none),
                _ => false,
            };
            if !valid_slot {
                return Err(WriteError::Invalid);
            }
            if !try_charge(NODE_BYTES) {
                return Err(WriteError::Storage);
            }
            let field = NativeField::Scalar {
                bits,
                kind,
                valid,
                charged: true,
            };
            if self.set_field(index, field) {
                Ok(())
            } else {
                refund(NODE_BYTES);
                Err(WriteError::Invalid)
            }
        }

        pub(crate) fn set_unit(&mut self, index: usize) -> bool {
            self.set_field(index, NativeField::Unit)
        }

        fn set_field(&mut self, index: usize, value: NativeField) -> bool {
            let Kind::Building { fields, .. } = &mut self.kind else {
                return false;
            };
            let Some(slot) = fields.get_mut(index) else {
                return false;
            };
            if slot.is_some() {
                return false;
            }
            *slot = Some(value);
            true
        }

        pub(crate) fn set_alias(&mut self, index: usize, source: &Self) -> Result<(), WriteError> {
            let (value, charged) = match &source.kind {
                Kind::Scalar { bits, kind, valid } => (
                    NativeField::Scalar {
                        bits: *bits,
                        kind: *kind,
                        valid: *valid,
                        charged: true,
                    },
                    true,
                ),
                Kind::Unit => (NativeField::Unit, false),
                Kind::Record(record) => (NativeField::Record(Arc::clone(record)), false),
                _ => return Err(WriteError::Invalid),
            };
            if charged && !try_charge(NODE_BYTES) {
                return Err(WriteError::Storage);
            }
            if self.set_field(index, value) {
                Ok(())
            } else {
                if charged {
                    refund(NODE_BYTES);
                }
                Err(WriteError::Invalid)
            }
        }

        pub(crate) fn seal(&mut self) -> Result<(), WriteError> {
            let Kind::Building { tags, fields } = &self.kind else {
                return Err(WriteError::Invalid);
            };
            if fields.iter().any(Option::is_none) {
                return Err(WriteError::Invalid);
            }
            let tags = *tags;
            let mut values = Vec::new();
            if values.try_reserve_exact(fields.len()).is_err() {
                return Err(WriteError::Storage);
            }
            let old = std::mem::replace(&mut self.kind, Kind::Empty);
            let Kind::Building { fields, .. } = old else {
                return Err(WriteError::Invalid);
            };
            for field in fields {
                values.push(field.expect("checked complete"));
            }
            self.kind = Kind::Record(Arc::new(NativeRecord {
                tags,
                fields: values,
            }));
            Ok(())
        }

        pub(crate) fn field_count(&self) -> Option<usize> {
            match &self.kind {
                Kind::Record(record) => Some(record.fields.len()),
                _ => None,
            }
        }

        fn field(&self, index: usize) -> Option<&NativeField> {
            match &self.kind {
                Kind::Record(record) => record.fields.get(index),
                _ => None,
            }
        }

        pub(crate) fn field_kind(&self, index: usize) -> Option<RootKind> {
            Some(match self.field(index)? {
                NativeField::Scalar { .. } => RootKind::Scalar,
                NativeField::Unit => RootKind::Unit,
                NativeField::Record(_) => RootKind::Record,
            })
        }

        pub(crate) fn field_i32(&self, index: usize) -> Option<i32> {
            match self.field(index)? {
                NativeField::Scalar {
                    bits, kind, valid, ..
                } if *kind == NumericKind::Integer(IntegerKind::I32) && *valid => {
                    u32::try_from(*bits).ok().map(|bits| bits as i32)
                }
                _ => None,
            }
        }

        #[allow(
            dead_code,
            reason = "typed scalar storage prerequisite pending plan admission; exercised by helper and native tests"
        )]
        pub(crate) fn field_numeric(&self, index: usize) -> Option<NumericSlot> {
            match self.field(index)? {
                NativeField::Scalar {
                    bits, kind, valid, ..
                } => Some(NumericSlot {
                    kind: *kind,
                    bits: *bits,
                    valid: *valid,
                }),
                _ => None,
            }
        }

        pub(crate) fn project(&self, index: usize, dest: &mut Self) -> bool {
            if !matches!(dest.kind, Kind::Empty) {
                return false;
            }
            let Some(field) = self.field(index) else {
                return false;
            };
            match field {
                NativeField::Scalar {
                    bits, kind, valid, ..
                } => {
                    dest.kind = Kind::Scalar {
                        bits: *bits,
                        kind: *kind,
                        valid: *valid,
                    };
                }
                NativeField::Unit => {
                    refund(NODE_BYTES);
                    dest.kind = Kind::Unit;
                }
                NativeField::Record(record) => {
                    refund(NODE_BYTES);
                    dest.kind = Kind::Record(Arc::clone(record));
                }
            }
            true
        }

        pub(crate) fn tag(&self, word: usize) -> Option<i64> {
            let Kind::Record(record) = &self.kind else {
                return None;
            };
            record.tags.get(word).copied()
        }

        pub(crate) fn same(&self, other: &Self) -> Option<bool> {
            match (&self.kind, &other.kind) {
                (Kind::Record(left), Kind::Record(right)) => Some(Arc::ptr_eq(left, right)),
                (
                    Kind::Scalar {
                        bits: left_bits,
                        kind: left_kind,
                        valid: left_valid,
                    },
                    Kind::Scalar {
                        bits: right_bits,
                        kind: right_kind,
                        valid: right_valid,
                    },
                ) => Some(
                    left_bits == right_bits && left_kind == right_kind && left_valid == right_valid,
                ),
                (Kind::Unit, Kind::Unit) => Some(true),
                _ => None,
            }
        }

        pub(crate) fn alias_from(&mut self, source: &Self) -> bool {
            if !matches!(self.kind, Kind::Empty) {
                return false;
            }
            match &source.kind {
                Kind::Scalar { bits, kind, valid } => {
                    self.kind = Kind::Scalar {
                        bits: *bits,
                        kind: *kind,
                        valid: *valid,
                    };
                }
                Kind::Unit => {
                    refund(NODE_BYTES);
                    self.kind = Kind::Unit;
                }
                Kind::Record(record) => {
                    refund(NODE_BYTES);
                    self.kind = Kind::Record(Arc::clone(record));
                }
                _ => return false,
            }
            true
        }

        #[cfg(test)]
        pub(crate) fn live_count() -> usize {
            LIVE.with(Cell::get)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            match &self.kind {
                Kind::Empty | Kind::Scalar { .. } => refund(NODE_BYTES),
                Kind::Unit | Kind::Record(_) => {}
                Kind::Building { fields, .. } => {
                    let scalars = fields
                        .iter()
                        .flatten()
                        .filter(|field| matches!(field, NativeField::Scalar { charged: true, .. }))
                        .count();
                    refund(
                        NODE_BYTES
                            .saturating_add(ARRAY_BYTES)
                            .saturating_add(FIELD_BYTES.saturating_mul(fields.len()))
                            .saturating_add(NODE_BYTES.saturating_mul(scalars)),
                    );
                }
            }
            #[cfg(test)]
            LIVE.with(|live| live.set(live.get() - 1));
        }
    }

    #[cfg(test)]
    pub(super) fn retained_bytes() -> usize {
        RETAINED.with(Cell::get)
    }

    #[cfg(test)]
    pub(super) fn set_retained_limit(limit: usize) -> Result<usize, usize> {
        let current = RETAINED.with(Cell::get);
        if limit < current {
            return Err(current);
        }
        Ok(LIMIT.with(|value| value.replace(limit)))
    }
}

#[cfg(test)]
pub(super) fn retained_bytes() -> usize {
    storage::retained_bytes()
}

#[cfg(test)]
pub(super) fn set_retained_limit(limit: usize) -> Result<usize, usize> {
    storage::set_retained_limit(limit)
}

pub(super) use storage::Root;
