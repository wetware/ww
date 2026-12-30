//! Each named value owns one root slot. Reservation precedes evaluation.
//! Dropping a reservation or a published root releases exactly that slot.
//! Composite roots are immutable after sealing; builders live only in the
//! reserved root and are abandoned with it.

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

#[cfg(target_arch = "wasm32")]
mod storage {
    use super::RootKind;

    #[link(wasm_import_module = "glia-private")]
    unsafe extern "C" {
        fn reserve() -> u64;
        fn put(dest: u64, bits: i32) -> i32;
        fn alias(dest: u64, src: u64) -> i32;
        fn read(src: u64) -> i64;
        fn release(root: u64) -> i32;
        fn root_kind(root: u64) -> i32;
        fn record_new(dest: u64, tag0: i64, tag1: i64, tag2: i64, arity: i32) -> i32;
        fn record_set_i32(dest: u64, index: i32, value: i32) -> i32;
        fn record_set_unit(dest: u64, index: i32) -> i32;
        fn record_set_alias(dest: u64, index: i32, src: u64) -> i32;
        fn record_seal(dest: u64) -> i32;
        fn field_count(root: u64) -> i32;
        fn field_kind(root: u64, index: i32) -> i32;
        fn field_i32(root: u64, index: i32) -> i64;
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

        pub(crate) fn kind(&self) -> Option<RootKind> {
            RootKind::from_i32(unsafe { root_kind(self.0) })
        }

        pub(crate) fn record(&mut self, tags: [i64; 3], arity: usize) -> bool {
            let Ok(arity) = i32::try_from(arity) else {
                return false;
            };
            unsafe { record_new(self.0, tags[0], tags[1], tags[2], arity) == 1 }
        }

        pub(crate) fn set_i32(&mut self, index: usize, value: i32) -> bool {
            let Ok(index) = i32::try_from(index) else {
                return false;
            };
            unsafe { record_set_i32(self.0, index, value) == 1 }
        }

        pub(crate) fn set_unit(&mut self, index: usize) -> bool {
            let Ok(index) = i32::try_from(index) else {
                return false;
            };
            unsafe { record_set_unit(self.0, index) == 1 }
        }

        pub(crate) fn set_alias(&mut self, index: usize, source: &Self) -> bool {
            let Ok(index) = i32::try_from(index) else {
                return false;
            };
            unsafe { record_set_alias(self.0, index, source.0) == 1 }
        }

        pub(crate) fn seal(&mut self) -> bool {
            unsafe { record_seal(self.0) == 1 }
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
#[cfg(not(target_arch = "wasm32"))]
mod storage {
    use super::RootKind;
    use std::sync::Arc;

    #[cfg(test)]
    use std::cell::Cell;

    #[cfg(test)]
    thread_local! {
        static LIVE: Cell<usize> = const { Cell::new(0) };
    }

    #[derive(Clone)]
    enum NativeField {
        Scalar(i32),
        Unit,
        Record(Arc<NativeRecord>),
    }

    struct NativeRecord {
        tags: [i64; 3],
        fields: Vec<NativeField>,
    }

    enum Kind {
        Empty,
        Scalar(i32),
        Unit,
        Record(Arc<NativeRecord>),
        Building {
            tags: [i64; 3],
            fields: Vec<Option<NativeField>>,
        },
    }

    pub(crate) struct Root {
        kind: Kind,
    }

    impl Root {
        pub(crate) fn reserve() -> Option<Self> {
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
            self.kind = Kind::Scalar(n);
            true
        }

        pub(crate) fn read(&self) -> Option<i32> {
            match self.kind {
                Kind::Scalar(n) => Some(n),
                _ => None,
            }
        }

        pub(crate) fn kind(&self) -> Option<RootKind> {
            Some(match self.kind {
                Kind::Empty => RootKind::Empty,
                Kind::Scalar(_) => RootKind::Scalar,
                Kind::Record(_) => RootKind::Record,
                Kind::Unit => RootKind::Unit,
                Kind::Building { .. } => RootKind::Building,
            })
        }

        pub(crate) fn record(&mut self, tags: [i64; 3], arity: usize) -> bool {
            if arity > 8192 || !matches!(self.kind, Kind::Empty) {
                return false;
            }
            let mut fields = Vec::new();
            if fields.try_reserve_exact(arity).is_err() {
                return false;
            }
            fields.resize_with(arity, || None);
            self.kind = Kind::Building { tags, fields };
            true
        }

        pub(crate) fn set_i32(&mut self, index: usize, value: i32) -> bool {
            self.set_field(index, NativeField::Scalar(value))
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

        pub(crate) fn set_alias(&mut self, index: usize, source: &Self) -> bool {
            let value = match &source.kind {
                Kind::Scalar(value) => NativeField::Scalar(*value),
                Kind::Unit => NativeField::Unit,
                Kind::Record(record) => NativeField::Record(Arc::clone(record)),
                _ => return false,
            };
            self.set_field(index, value)
        }

        pub(crate) fn seal(&mut self) -> bool {
            let Kind::Building { tags, fields } = &mut self.kind else {
                return false;
            };
            let tags = *tags;
            if fields.iter().any(Option::is_none) {
                return false;
            }
            let mut values = Vec::new();
            if values.try_reserve_exact(fields.len()).is_err() {
                return false;
            }
            for value in fields.iter().flatten() {
                values.push(value.clone());
            }
            self.kind = Kind::Record(Arc::new(NativeRecord {
                tags,
                fields: values,
            }));
            true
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
                NativeField::Scalar(_) => RootKind::Scalar,
                NativeField::Unit => RootKind::Unit,
                NativeField::Record(_) => RootKind::Record,
            })
        }

        pub(crate) fn field_i32(&self, index: usize) -> Option<i32> {
            match self.field(index)? {
                NativeField::Scalar(value) => Some(*value),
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
            dest.kind = match field {
                NativeField::Scalar(value) => Kind::Scalar(*value),
                NativeField::Unit => Kind::Unit,
                NativeField::Record(record) => Kind::Record(Arc::clone(record)),
            };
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
                (Kind::Scalar(left), Kind::Scalar(right)) => Some(left == right),
                (Kind::Unit, Kind::Unit) => Some(true),
                _ => None,
            }
        }

        pub(crate) fn alias_from(&mut self, source: &Self) -> bool {
            if !matches!(self.kind, Kind::Empty) {
                return false;
            }
            self.kind = match &source.kind {
                Kind::Scalar(value) => Kind::Scalar(*value),
                Kind::Unit => Kind::Unit,
                Kind::Record(record) => Kind::Record(Arc::clone(record)),
                _ => return false,
            };
            true
        }

        #[cfg(test)]
        pub(crate) fn live_count() -> usize {
            LIVE.with(Cell::get)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            #[cfg(test)]
            LIVE.with(|live| live.set(live.get() - 1));
        }
    }
}

pub(super) use storage::Root;
