//! Shared ground types, compact program-local type identities and machine
//! layouts. Analysis graph handles are normalized before planning so lowering
//! never keys storage by raw graph IDs. All structural keys are flat Copy
//! values referencing interned child ids, avoiding recursive heap layout,
//! deep-type stack recursion and infallible per-node allocations.
use std::collections::HashMap;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct TypeId(pub(crate) u32);

impl TypeId {
    pub(crate) fn index(self) -> usize {
        self.0 as usize
    }
}

/// Ground type shape. Maps, functions and recursive boxed types are absent:
/// composed types reference already-interned child ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TypeKey {
    Unit,
    I32,
    Bool,
    Byte,
    OptionByte,
    String,
    Option(TypeId),
    List(TypeId),
    Pair(TypeId, TypeId),
}

impl TypeKey {
    pub(crate) fn is_managed(self) -> bool {
        matches!(self, Self::Option(_) | Self::List(_) | Self::Pair(..))
    }

}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Machine {
    I32,
    Ref(TypeId),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TypeTable {
    keys: Vec<TypeKey>,
    map: HashMap<TypeKey, TypeId>,
}

impl TypeTable {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn len(&self) -> usize {
        self.keys.len()
    }

    pub(crate) fn key(&self, id: TypeId) -> TypeKey {
        self.keys[id.0 as usize]
    }

    pub(crate) fn get_key(&self, key: TypeKey) -> Option<TypeId> {
        self.map.get(&key).copied()
    }

    pub(crate) fn intern_key(&mut self, key: TypeKey) -> Result<TypeId, ()> {
        if let Some(id) = self.map.get(&key) {
            return Ok(*id);
        }
        let id = TypeId(self.keys.len() as u32);
        self.keys.try_reserve(1).map_err(|_| ())?;
        self.map.try_reserve(1).map_err(|_| ())?;
        self.keys.push(key);
        self.map.insert(key, id);
        Ok(id)
    }

    pub(crate) fn value_kind(&mut self, key: TypeKey) -> Result<ValueKind, ()> {
        let id = self.intern_key(key)?;
        Ok(self.kind_of_id(id))
    }

    pub(crate) fn kind_of_id(&self, id: TypeId) -> ValueKind {
        match self.key(id) {
            TypeKey::Unit => ValueKind::Scalar(Scalar::Unit),
            TypeKey::I32 => ValueKind::Scalar(Scalar::I32),
            TypeKey::Bool => ValueKind::Scalar(Scalar::Bool),
            TypeKey::Byte => ValueKind::Byte,
            TypeKey::OptionByte => ValueKind::OptionByte,
            TypeKey::String => ValueKind::Scalar(Scalar::Text),
            TypeKey::Option(_) | TypeKey::List(_) | TypeKey::Pair(..) => ValueKind::Managed(id),
        }
    }

    pub(crate) fn key_field_count_id(&self, id: TypeId) -> usize {
        match self.key(id) {
            TypeKey::Unit => 0,
            TypeKey::String => 2,
            _ => 1,
        }
    }

    pub(crate) fn key_field_machine_id(&self, id: TypeId, index: usize) -> Machine {
        match self.key(id) {
            TypeKey::Unit => unreachable!("unit has no fields"),
            TypeKey::String => {
                debug_assert!(index < 2);
                Machine::I32
            }
            TypeKey::I32
            | TypeKey::Bool
            | TypeKey::Byte
            | TypeKey::OptionByte => Machine::I32,
            TypeKey::Option(_) | TypeKey::List(_) | TypeKey::Pair(..) => Machine::Ref(id),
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

impl ValueKind {
    pub(crate) const UNIT: Self = Self::Scalar(Scalar::Unit);
    pub(crate) const TEXT: Self = Self::Scalar(Scalar::Text);

    pub(crate) fn width(self, _types: &TypeTable) -> usize {
        match self {
            Self::Scalar(Scalar::Unit) => 0,
            Self::Scalar(Scalar::Text) => 2,
            _ => 1,
        }
    }

    pub(crate) fn key(self, types: &TypeTable) -> TypeKey {
        match self {
            Self::Scalar(Scalar::Unit) => TypeKey::Unit,
            Self::Scalar(Scalar::I32) => TypeKey::I32,
            Self::Scalar(Scalar::Bool) => TypeKey::Bool,
            Self::Scalar(Scalar::Text) => TypeKey::String,
            Self::Byte => TypeKey::Byte,
            Self::OptionByte => TypeKey::OptionByte,
            Self::Managed(id) => types.key(id),
        }
    }

    pub(crate) fn is_managed(self) -> bool {
        matches!(self, Self::Managed(_))
    }
}
