//! Shared declaration identities and payload templates. A declaration
//! identity is stable across graphs, interface copies and diamond imports.
use super::{push, Error, Origin, Requirement, Shape, Transaction, Ty};
use crate::numeric::IntegerKind;

mod resolve;
#[cfg(test)]
mod tests;
use crate::{source::ModuleGeneration, Span};

/// Nominal identity within one source table or session. Keep the defining
/// analysis for access to its current diagnostic slots and spans.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeclarationId {
    table: u64,
    source: u32,
    ordinal: u32,
}

impl DeclarationId {
    pub const fn new(source: u32, ordinal: u32) -> Self {
        Self {
            table: 0,
            source,
            ordinal,
        }
    }

    pub(crate) fn in_module(generation: ModuleGeneration, ordinal: u32) -> Self {
        Self {
            table: generation.owner,
            source: generation.slot,
            ordinal,
        }
    }

    pub(crate) fn belongs_to(self, generation: ModuleGeneration) -> bool {
        self.same_group(Self::in_module(generation, 0))
    }

    pub(super) fn same_group(self, other: Self) -> bool {
        self.source == other.source && self.table == other.table
    }

    /// Submission revision or defining owner's slot. For a session import
    /// use ModuleIdentity::slot for diagnostics in the current source table.
    pub const fn source(self) -> u32 {
        self.source
    }

    pub const fn ordinal(self) -> u32 {
        self.ordinal
    }
}

/// Constructor identity within one declaration. The ordinal follows source
/// order in the declaration body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConstructorId {
    declaration: DeclarationId,
    ordinal: u32,
}

impl ConstructorId {
    pub const fn new(declaration: DeclarationId, ordinal: u32) -> Self {
        Self {
            declaration,
            ordinal,
        }
    }

    pub const fn declaration(self) -> DeclarationId {
        self.declaration
    }

    pub const fn ordinal(self) -> u32 {
        self.ordinal
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeVisibility {
    /// Visible only in the defining module or compilation unit.
    Private,
    /// The type and every constructor are visible to importers.
    Public,
    /// The type is nameable by importers; its representation stays private.
    Opaque,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeParameter {
    pub span: Span,
    /// Parameter spelling including the leading apostrophe, for diagnostics.
    pub name: String,
}

/// A postorder template. Each child is an earlier node index. A nominal
/// reference points to its declaration without unfolding its payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeTemplate {
    pub span: Span,
    nodes: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Node {
    span: Span,
    kind: TypeTemplateKind,
    // Set on parameter occurrences after key propagation through the group.
    key_parameter: bool,
    arguments: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeTemplateKind {
    Unit,
    Integer(IntegerKind),
    Bool,
    String,
    Bytes,
    Variable(u32),
    Option,
    List,
    Map,
    Pair,
    Tuple,
    Nominal(DeclarationId),
}

impl TypeTemplate {
    pub fn nodes(&self) -> impl ExactSizeIterator<Item = (&Span, TypeTemplateKind, &[usize])> {
        self.nodes
            .iter()
            .map(|n| (&n.span, n.kind, n.arguments.as_slice()))
    }

    /// Substitute the same parameter handles at each occurrence, even in
    /// another nominal application. Never instantiate its constructors.
    /// Discharge new key obligations with [Transaction::check_equality].
    pub fn instantiate(&self, tx: &mut Transaction<'_>, parameters: &[Ty]) -> Result<Ty, Error> {
        tx.attempt(|tx| {
            use TypeTemplateKind as K;
            let mut types = Vec::new();
            let mut arguments = Vec::new();
            for node in &self.nodes {
                let kind = node.kind;
                let children = &node.arguments;
                tx.charge(1 + children.len())?;
                arguments.clear();
                for &index in children {
                    push(&mut arguments, types[index])?;
                }
                let ty = match kind {
                    K::Unit => tx.alloc(Shape::Unit)?,
                    K::Integer(kind) => tx.alloc(Shape::Integer(kind))?,
                    K::Bool => tx.alloc(Shape::Bool)?,
                    K::String => tx.alloc(Shape::String)?,
                    K::Bytes => tx.alloc(Shape::Bytes)?,
                    K::Variable(i) => {
                        let ty = *parameters.get(i as usize).ok_or(Error::InvalidHandle)?;
                        if node.key_parameter {
                            // A losing handle can still carry its old constraint.
                            let (root, argument) = tx.find(ty)?;
                            if argument.requirement != Requirement::Key {
                                tx.require_key(root)?;
                            }
                        } else {
                            tx.node(ty)?;
                        }
                        ty
                    }
                    K::Option => tx.alloc(Shape::Option(arguments[0]))?,
                    K::List => tx.alloc(Shape::List(arguments[0]))?,
                    K::Map => tx.alloc_validated(Shape::Map(arguments[0], arguments[1]))?,
                    K::Pair => tx.alloc(Shape::Pair(arguments[0], arguments[1]))?,
                    K::Tuple => tx.alloc_tuple(&arguments)?,
                    K::Nominal(id) => tx.alloc_nominal(id, &arguments)?,
                };
                push(&mut types, ty)?;
            }
            types.pop().ok_or(Error::InvalidHandle)
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConstructorDeclaration {
    pub id: ConstructorId,
    pub name: String,
    pub origin: Origin,
    pub span: Span,
    /// At most one payload. A tuple is one payload.
    pub payload: Option<TypeTemplate>,
}

/// Compact structural-equality summary for one declaration. `comparable`
/// says the representation contains no function or inaccessible opaque
/// field. `parameters` lists parameter positions whose actual arguments must
/// support equality. Parameters used only as markers do not appear.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EqualitySummary {
    pub comparable: bool,
    pub parameters: Vec<u32>,
}

impl EqualitySummary {
    pub const fn comparable() -> Self {
        Self {
            comparable: true,
            parameters: Vec::new(),
        }
    }

    pub const fn ineligible() -> Self {
        Self {
            comparable: false,
            parameters: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeDeclaration {
    pub id: DeclarationId,
    pub name: String,
    pub origin: Origin,
    pub span: Span,
    pub parameters: Vec<TypeParameter>,
    pub visibility: TypeVisibility,
    pub constructors: Vec<ConstructorDeclaration>,
    /// Inside the defining module.
    pub equality: EqualitySummary,
    /// As seen by clients, including opaque fields reached through other declarations.
    pub public_equality: EqualitySummary,
    /// Type parameter positions whose arguments must be eligible map keys.
    pub key_parameters: Vec<u32>,
}

impl TypeDeclaration {
    pub fn constructor(&self, name: &str) -> Option<&ConstructorDeclaration> {
        self.constructors.iter().find(|item| item.name == name)
    }

    pub fn constructor_by_id(&self, id: ConstructorId) -> Option<&ConstructorDeclaration> {
        self.constructors
            .get(id.ordinal as usize)
            .filter(|item| item.id == id)
    }

    /// Each construction or pattern receives fresh parameters.
    /// After unification, resolve any key obligations with
    /// [Transaction::check_equality] before committing.
    pub fn instantiate(
        &self,
        tx: &mut Transaction<'_>,
        id: ConstructorId,
    ) -> Result<(Ty, Option<Ty>), Error> {
        tx.attempt(|tx| {
            let constructor = self.constructor_by_id(id).ok_or(Error::InvalidHandle)?;
            let mut arguments = Vec::new();
            let mut keys = self.key_parameters.iter().copied().peekable();
            for index in 0..self.arity() {
                let parameter = if keys.next_if_eq(&(index as u32)).is_some() {
                    tx.fresh_key()?
                } else {
                    tx.alloc(Shape::Variable)?
                };
                push(&mut arguments, parameter)?;
            }
            if keys.next().is_some() {
                return Err(Error::InvalidHandle);
            }
            let nominal = tx.alloc_nominal(self.id, &arguments)?;
            let payload = constructor
                .payload
                .as_ref()
                .map(|field| field.instantiate(tx, &arguments))
                .transpose()?;
            Ok((nominal, payload))
        })
    }

    pub fn arity(&self) -> usize {
        self.parameters.len()
    }
}
