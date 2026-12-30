//! Session-interned ground type identity for persistent composite values.
//! Block-local TypeId values are normalized through the defining declarations
//! and type arguments; runtime storage, patterns and equality retain only the
//! resulting stable descriptors.

use super::{charge, Failure};
use glia_frontend::analysis::session::Checked;
use glia_frontend::phrase::{Kind, Operation, Pattern, TypeId, TypeKey, TypeTable};
use glia_frontend::types::{DeclarationId, Error, TypeDeclaration, TypeVisibility};

pub(super) const UNIT_DESCRIPTOR: u64 = 1;
pub(super) const I32_DESCRIPTOR: u64 = 2;
pub(super) const BOOL_DESCRIPTOR: u64 = 3;
const MAX_REGISTRY_BYTES: usize = 1 << 20;

#[derive(Clone, Copy)]
pub(super) struct Checkpoint {
    entries: usize,
    declarations: usize,
    bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum DescriptorKey {
    Unit,
    I32,
    Bool,
    Byte,
    OptionByte,
    String,
    Option(u64),
    List(u64),
    Pair(u64, u64),
    Tuple(Vec<u64>),
    Nominal(DeclarationId, Vec<u64>),
}

#[derive(Clone, Debug)]
pub(super) struct DeclarationInfo {
    pub name: String,
    pub visibility: TypeVisibility,
    pub constructors: Vec<String>,
}

impl DeclarationInfo {
    pub(super) fn constructor(&self, ordinal: u32) -> Option<&str> {
        self.constructors.get(ordinal as usize).map(String::as_str)
    }
}

#[derive(Default)]
pub(super) struct TypeRegistry {
    entries: Vec<DescriptorKey>,
    declarations: Vec<(DeclarationId, DeclarationInfo)>,
    bytes: usize,
}

impl TypeRegistry {
    pub(super) fn new() -> Self {
        let entries = vec![DescriptorKey::Unit, DescriptorKey::I32, DescriptorKey::Bool];
        let bytes = entries.capacity() * size_of::<DescriptorKey>();
        Self {
            entries,
            declarations: Vec::new(),
            bytes,
        }
    }

    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(super) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            entries: self.entries.len(),
            declarations: self.declarations.len(),
            bytes: self.bytes,
        }
    }

    pub(super) fn rollback(&mut self, checkpoint: Checkpoint) {
        self.entries.truncate(checkpoint.entries);
        self.declarations.truncate(checkpoint.declarations);
        self.bytes = checkpoint.bytes;
    }

    pub(super) fn entry(&self, descriptor: u64) -> Option<&DescriptorKey> {
        let index = usize::try_from(descriptor.checked_sub(1)?).ok()?;
        self.entries.get(index)
    }

    pub(super) fn declaration(&self, id: DeclarationId) -> Option<&DeclarationInfo> {
        self.declarations
            .iter()
            .find(|(declaration, _)| *declaration == id)
            .map(|(_, info)| info)
    }

    fn intern_key(
        &mut self,
        key: DescriptorKey,
        catalog: &Catalog,
        work: &mut u32,
    ) -> Result<u64, Failure> {
        charge(work, self.entries.len() + 1)?;
        if let Some(index) = self.entries.iter().position(|existing| *existing == key) {
            return Ok(index as u64 + 1);
        }
        self.entries.try_reserve(1).map_err(|_| Error::Allocation)?;
        self.bytes = self
            .bytes
            .saturating_add(size_of::<DescriptorKey>())
            .saturating_add(key_bytes(&key));
        if let DescriptorKey::Nominal(id, _) = &key {
            self.intern_declaration(*id, catalog, work)?;
        }
        self.entries.push(key);
        Ok(self.entries.len() as u64)
    }

    fn insert_declaration(
        &mut self,
        id: DeclarationId,
        declaration: &DeclarationInfo,
        work: &mut u32,
    ) -> Result<(), Failure> {
        if self.declaration(id).is_some() {
            return Ok(());
        }
        charge(work, 1 + declaration.name.len())?;
        let mut name = String::new();
        name.try_reserve_exact(declaration.name.len())
            .map_err(|_| Error::Allocation)?;
        name.push_str(&declaration.name);
        let mut constructors = Vec::new();
        constructors
            .try_reserve_exact(declaration.constructors.len())
            .map_err(|_| Error::Allocation)?;
        let mut constructor_bytes = 0usize;
        for constructor in &declaration.constructors {
            charge(work, 1 + constructor.len())?;
            let mut owned = String::new();
            owned
                .try_reserve_exact(constructor.len())
                .map_err(|_| Error::Allocation)?;
            owned.push_str(constructor);
            constructor_bytes = constructor_bytes.saturating_add(owned.len());
            constructors.push(owned);
        }
        let added = size_of::<(DeclarationId, DeclarationInfo)>()
            .saturating_add(name.len())
            .saturating_add(constructor_bytes);
        if self.bytes.saturating_add(added) > MAX_REGISTRY_BYTES {
            return Err(Failure::Limit);
        }
        self.declarations
            .try_reserve(1)
            .map_err(|_| Error::Allocation)?;
        self.bytes = self.bytes.saturating_add(added);
        self.declarations.push((
            id,
            DeclarationInfo {
                name,
                visibility: declaration.visibility,
                constructors,
            },
        ));
        Ok(())
    }

    fn intern_declaration(
        &mut self,
        id: DeclarationId,
        catalog: &Catalog,
        work: &mut u32,
    ) -> Result<(), Failure> {
        if self.declaration(id).is_some() {
            return Ok(());
        }
        let Some(declaration) = catalog.declaration(id) else {
            return Ok(());
        };
        self.insert_declaration(id, declaration, work)
    }

    pub(super) fn remember(&mut self, catalog: &Catalog, work: &mut u32) -> Result<(), Failure> {
        for (id, declaration) in &catalog.items {
            self.insert_declaration(*id, declaration, work)?;
        }
        Ok(())
    }

    pub(super) fn intern_type(
        &mut self,
        types: &TypeTable,
        id: TypeId,
        catalog: &Catalog,
        work: &mut u32,
    ) -> Result<u64, Failure> {
        let mut active = Vec::new();
        self.resolve(types, id, catalog, work, &mut active)
    }

    fn resolve(
        &mut self,
        types: &TypeTable,
        id: TypeId,
        catalog: &Catalog,
        work: &mut u32,
        active: &mut Vec<TypeId>,
    ) -> Result<u64, Failure> {
        charge(work, 1)?;
        if active.contains(&id) {
            return Err(Error::InfiniteType.into());
        }
        active.try_reserve(1).map_err(|_| Error::Allocation)?;
        active.push(id);
        let shape = types.shape(id).ok_or(Error::InvalidHandle)?;
        let key = match shape {
            TypeKey::Unit => DescriptorKey::Unit,
            TypeKey::I32 => DescriptorKey::I32,
            TypeKey::Bool => DescriptorKey::Bool,
            TypeKey::Byte => DescriptorKey::Byte,
            TypeKey::OptionByte => DescriptorKey::OptionByte,
            TypeKey::String => DescriptorKey::String,
            TypeKey::Option(inner) => {
                let inner = self.resolve(types, inner, catalog, work, active)?;
                DescriptorKey::Option(inner)
            }
            TypeKey::List(inner) => {
                let inner = self.resolve(types, inner, catalog, work, active)?;
                DescriptorKey::List(inner)
            }
            TypeKey::Pair(left, right) => {
                let left = self.resolve(types, left, catalog, work, active)?;
                let right = self.resolve(types, right, catalog, work, active)?;
                DescriptorKey::Pair(left, right)
            }
            TypeKey::Tuple(seq) => {
                let arguments = types.arguments(seq).ok_or(Error::InvalidHandle)?;
                let mut children = Vec::new();
                children
                    .try_reserve_exact(arguments.len())
                    .map_err(|_| Error::Allocation)?;
                for &argument in arguments {
                    children.push(self.resolve(types, argument, catalog, work, active)?);
                }
                DescriptorKey::Tuple(children)
            }
            TypeKey::Nominal(seq) => {
                let declaration = types.declaration(seq).ok_or(Error::InvalidHandle)?;
                let arguments = types.arguments(seq).ok_or(Error::InvalidHandle)?;
                let mut children = Vec::new();
                children
                    .try_reserve_exact(arguments.len())
                    .map_err(|_| Error::Allocation)?;
                for &argument in arguments {
                    children.push(self.resolve(types, argument, catalog, work, active)?);
                }
                DescriptorKey::Nominal(declaration, children)
            }
        };
        active.pop();
        self.intern_key(key, catalog, work)
    }
}

fn key_bytes(key: &DescriptorKey) -> usize {
    match key {
        DescriptorKey::Tuple(items) | DescriptorKey::Nominal(_, items) => {
            items.capacity().saturating_mul(size_of::<u64>())
        }
        _ => 0,
    }
}

pub(super) struct Catalog {
    items: Vec<(DeclarationId, DeclarationInfo)>,
}

fn owned_info(declaration: &TypeDeclaration, work: &mut u32) -> Result<DeclarationInfo, Failure> {
    charge(work, 1 + declaration.name.len())?;
    let mut name = String::new();
    name.try_reserve_exact(declaration.name.len())
        .map_err(|_| Error::Allocation)?;
    name.push_str(&declaration.name);
    let mut constructors = Vec::new();
    constructors
        .try_reserve_exact(declaration.constructors.len())
        .map_err(|_| Error::Allocation)?;
    for constructor in &declaration.constructors {
        charge(work, 1 + constructor.name.len())?;
        let mut owned = String::new();
        owned
            .try_reserve_exact(constructor.name.len())
            .map_err(|_| Error::Allocation)?;
        owned.push_str(&constructor.name);
        constructors.push(owned);
    }
    Ok(DeclarationInfo {
        name,
        visibility: declaration.visibility,
        constructors,
    })
}

impl Catalog {
    pub(super) fn new<V>(view: &Checked<'_, V>, work: &mut u32) -> Result<Self, Failure> {
        let mut items = Vec::new();
        let dependency_count: usize = view
            .dependencies()
            .iter()
            .map(|dependency| dependency.type_declarations().len())
            .sum();
        items
            .try_reserve_exact(view.type_declarations().len() + dependency_count)
            .map_err(|_| Error::Allocation)?;
        for declaration in view.type_declarations() {
            items.push((declaration.id, owned_info(declaration, work)?));
        }
        for dependency in view.dependencies() {
            for declaration in dependency.type_declarations() {
                items.push((declaration.id, owned_info(declaration, work)?));
            }
        }
        items.sort_unstable_by_key(|(id, _)| *id);
        items.dedup_by_key(|(id, _)| *id);
        Ok(Self { items })
    }

    pub(super) fn declaration(&self, id: DeclarationId) -> Option<&DeclarationInfo> {
        self.items
            .binary_search_by_key(&id, |(declaration, _)| *declaration)
            .ok()
            .map(|index| &self.items[index].1)
    }
}

#[derive(Default)]
pub(super) struct TypeContext {
    descriptors: Vec<(TypeId, u64)>,
}

impl TypeContext {
    pub(super) fn descriptor(&self, id: TypeId) -> Option<u64> {
        self.descriptors
            .binary_search_by_key(&id, |(id, _)| *id)
            .ok()
            .map(|index| self.descriptors[index].1)
    }

    pub(super) fn retained(&self) -> usize {
        self.descriptors.capacity() * size_of::<(TypeId, u64)>()
    }
}

pub(super) fn context(
    registry: &mut TypeRegistry,
    catalog: &Catalog,
    types: &TypeTable,
    results: &[Option<TypeId>],
    patterns: &[Pattern],
    operations: &[Operation],
    work: &mut u32,
) -> Result<TypeContext, Failure> {
    let mut ids = Vec::new();
    ids.try_reserve_exact(results.len() + patterns.len() + operations.len())
        .map_err(|_| Error::Allocation)?;
    for id in results.iter().flatten() {
        ids.push(*id);
    }
    for pattern in patterns {
        ids.push(pattern.ty);
    }
    for operation in operations {
        if let Kind::Equal { operand, .. } = operation.kind {
            ids.push(operand);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    let mut descriptors = Vec::new();
    descriptors
        .try_reserve_exact(ids.len())
        .map_err(|_| Error::Allocation)?;
    for id in ids {
        let descriptor = registry.intern_type(types, id, catalog, work)?;
        descriptors.push((id, descriptor));
    }
    Ok(TypeContext { descriptors })
}
