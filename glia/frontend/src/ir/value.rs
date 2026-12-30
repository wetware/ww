//! Shared ground types, compact program-local type identities and machine
//! layouts. Analysis graph handles are normalized before planning so lowering
//! never keys storage by raw graph IDs. All structural keys are flat Copy
//! values referencing interned child ids, avoiding recursive heap layout,
//! deep-type stack recursion and infallible per-node allocations.
use std::collections::HashMap;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TypeId(pub(crate) u32);

impl TypeId {
    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SequenceId(pub(crate) u32);

/// Ground type shape. Maps, functions and recursive boxed types are absent:
/// composed types reference already-interned child ids. Tuple and nominal
/// applications reference an interned ordered sequence of argument ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypeKey {
    Unit,
    I32,
    Bool,
    Byte,
    OptionByte,
    String,
    Bytes,
    Option(TypeId),
    List(TypeId),
    Pair(TypeId, TypeId),
    Tuple(SequenceId),
    Nominal(SequenceId),
}

impl TypeKey {
    pub(crate) fn is_managed(self) -> bool {
        matches!(
            self,
            Self::Option(_) | Self::List(_) | Self::Pair(..) | Self::Tuple(_) | Self::Nominal(..)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Machine {
    I32,
    Ref(TypeId),
}

#[derive(Clone, Debug, Default)]
pub struct TypeTable {
    pub(super) keys: Vec<TypeKey>,
    map: HashMap<TypeKey, TypeId>,
    pub(super) sequences: Vec<(Option<crate::types::DeclarationId>, Vec<TypeId>)>,
}

impl TypeTable {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn len(&self) -> usize {
        self.keys.len()
    }

    pub(crate) fn key(&self, id: TypeId) -> TypeKey {
        self.keys[id.index()]
    }

    pub(crate) fn get_key(&self, key: TypeKey) -> Option<TypeId> {
        self.map.get(&key).copied()
    }

    pub(crate) fn intern_key(&mut self, key: TypeKey) -> Result<TypeId, ()> {
        if let Some(id) = self.get_key(key) {
            return Ok(id);
        }
        let id = TypeId(self.keys.len() as u32);
        self.keys.try_reserve(1).map_err(|_| ())?;
        self.map.try_reserve(1).map_err(|_| ())?;
        self.keys.push(key);
        self.map.insert(key, id);
        Ok(id)
    }

    pub(crate) fn sequence(&self, id: SequenceId) -> &[TypeId] {
        &self.sequences[id.0 as usize].1
    }

    /// IDs are local to one owned block. Never compare IDs across blocks.
    pub fn shape(&self, id: TypeId) -> Option<TypeKey> {
        self.keys.get(id.index()).copied()
    }

    /// Tuple components or nominal arguments, in source order.
    pub fn arguments(&self, id: SequenceId) -> Option<&[TypeId]> {
        self.sequences.get(id.0 as usize).map(|s| s.1.as_slice())
    }

    pub fn declaration(&self, id: SequenceId) -> Option<crate::types::DeclarationId> {
        self.sequences.get(id.0 as usize)?.0
    }

    /// Heap capacity of the compact keys and argument vectors in a phrase
    /// block. Excludes the inline table and the block's other vectors.
    pub fn retained_bytes(&self) -> usize {
        self.keys.capacity() * size_of::<TypeKey>()
            + self.sequences.capacity()
                * size_of::<(Option<crate::types::DeclarationId>, Vec<TypeId>)>()
            + self
                .sequences
                .iter()
                .map(|(_, args)| args.capacity() * size_of::<TypeId>())
                .sum::<usize>()
    }

    pub(crate) fn kind_of_id(&self, id: TypeId) -> ValueKind {
        match self.key(id) {
            TypeKey::Unit => ValueKind::Scalar(Scalar::Unit),
            TypeKey::I32 => ValueKind::Scalar(Scalar::I32),
            TypeKey::Bool => ValueKind::Scalar(Scalar::Bool),
            TypeKey::Byte => ValueKind::Byte,
            TypeKey::OptionByte => ValueKind::OptionByte,
            TypeKey::String => ValueKind::Scalar(Scalar::Text),
            TypeKey::Bytes => ValueKind::Scalar(Scalar::Bytes),
            TypeKey::Option(_)
            | TypeKey::List(_)
            | TypeKey::Pair(..)
            | TypeKey::Tuple(_)
            | TypeKey::Nominal(..) => ValueKind::Managed(id),
        }
    }

    pub(crate) fn key_field_count_id(&self, id: TypeId) -> usize {
        match self.key(id) {
            TypeKey::Unit => 0,
            TypeKey::String | TypeKey::Bytes => 2,
            _ => 1,
        }
    }

    pub(crate) fn key_field_machine_id(&self, id: TypeId, index: usize) -> Machine {
        match self.key(id) {
            TypeKey::Unit => unreachable!("unit has no fields"),
            TypeKey::String | TypeKey::Bytes => {
                debug_assert!(index < 2);
                Machine::I32
            }
            TypeKey::I32 | TypeKey::Bool | TypeKey::Byte | TypeKey::OptionByte => Machine::I32,
            TypeKey::Option(_)
            | TypeKey::List(_)
            | TypeKey::Pair(..)
            | TypeKey::Tuple(_)
            | TypeKey::Nominal(..) => Machine::Ref(id),
        }
    }

    pub(crate) fn managed_field_count(&self, id: TypeId) -> usize {
        match self.key(id) {
            TypeKey::Option(inner) => self.key_field_count_id(inner),
            TypeKey::List(elem) => self.key_field_count_id(elem) + 1,
            TypeKey::Pair(left, right) => {
                self.key_field_count_id(left) + self.key_field_count_id(right)
            }
            _ => unreachable!("non-managed type id"),
        }
    }

    pub(crate) fn managed_field_machine(&self, id: TypeId, index: usize) -> Machine {
        match self.key(id) {
            TypeKey::Option(inner) => self.key_field_machine_id(inner, index),
            TypeKey::List(elem) => {
                let head = self.key_field_count_id(elem);
                if index < head {
                    self.key_field_machine_id(elem, index)
                } else {
                    debug_assert_eq!(index, head);
                    Machine::Ref(id)
                }
            }
            TypeKey::Pair(left, right) => {
                let left_count = self.key_field_count_id(left);
                if index < left_count {
                    self.key_field_machine_id(left, index)
                } else {
                    self.key_field_machine_id(right, index - left_count)
                }
            }
            _ => unreachable!("non-managed type id"),
        }
    }

    pub(crate) fn managed_ids(&self) -> impl Iterator<Item = TypeId> + '_ {
        (0..self.keys.len())
            .filter(|&index| self.keys[index].is_managed())
            .map(|index| TypeId(index as u32))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Scalar {
    Unit,
    I32,
    Text,
    Bytes,
    Bool,
}

/// Representation selected for one ground value. Scalars, bytes and Option
/// Byte remain unboxed; ground pairs/options/lists use private WasmGC refs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ValueKind {
    Scalar(Scalar),
    Byte,
    OptionByte,
    Managed(TypeId),
}

impl crate::analysis::RangeOp {
    pub(crate) fn layout(self) -> (ValueKind, bool, ValueKind) {
        use crate::analysis::RangeOp::*;
        let bytes = ValueKind::Scalar(Scalar::Bytes);
        let text = ValueKind::TEXT;
        let int = ValueKind::Scalar(Scalar::I32);
        match self {
            StringBytes => (text, false, bytes),
            StringLen | RuneCount => (text, false, int),
            BytesLen => (bytes, false, int),
            StringGet => (text, true, ValueKind::OptionByte),
            BytesGet => (bytes, true, ValueKind::OptionByte),
            IsUtf8 => (bytes, false, ValueKind::Scalar(Scalar::Bool)),
        }
    }
}

impl ValueKind {
    pub(crate) const UNIT: Self = Self::Scalar(Scalar::Unit);
    pub(crate) fn is_byte_range(self) -> bool {
        matches!(self, Self::Scalar(Scalar::Text | Scalar::Bytes))
    }
    pub(crate) const TEXT: Self = Self::Scalar(Scalar::Text);

    pub(crate) fn width(self, _types: &TypeTable) -> usize {
        match self {
            Self::Scalar(Scalar::Unit) => 0,
            Self::Scalar(Scalar::Text | Scalar::Bytes) => 2,
            _ => 1,
        }
    }

    pub(crate) fn key(self, types: &TypeTable) -> TypeKey {
        match self {
            Self::Scalar(Scalar::Unit) => TypeKey::Unit,
            Self::Scalar(Scalar::I32) => TypeKey::I32,
            Self::Scalar(Scalar::Bool) => TypeKey::Bool,
            Self::Scalar(Scalar::Text) => TypeKey::String,
            Self::Scalar(Scalar::Bytes) => TypeKey::Bytes,
            Self::Byte => TypeKey::Byte,
            Self::OptionByte => TypeKey::OptionByte,
            Self::Managed(id) => types.key(id),
        }
    }
}
