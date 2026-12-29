//! Type names and constructors share the lifetime of the checked source.
//! A shell lookup searches published groups newest first. Module lookups
//! must be qualified and use only the selected interfaces.
use super::*;
use crate::types::{ConstructorId, TypeDeclaration, TypeVisibility};

impl Checker<'_, '_, '_> {
    pub(super) fn declare_types(
        &mut self,
        syntax: &[crate::TypeSyntax],
        generation: Option<crate::source::ModuleGeneration>,
    ) -> Result<()> {
        if syntax.is_empty() {
            return Ok(());
        }
        let context = &self.context;
        let declarations =
            TypeDeclaration::resolve(self.tx, self.source, generation, syntax, |tx, name| {
                for group in context.groups(tx, name.module.as_ref().map(|m| m.value.as_str()))? {
                    for decl in group.iter() {
                        tx.charge(1 + decl.name.len())?;
                        if decl.name == name.member.value {
                            return Ok(Some(decl));
                        }
                    }
                }
                Ok(None)
            })
            .map_err(|error| {
                use super::super::Failure;
                let (origin, problem) = match error {
                    Failure::DuplicateBinder(origin) => (origin, Problem::DuplicateBinder),
                    Failure::Unresolved(origin) => (origin, Problem::Unresolved),
                    Failure::Unsupported(origin) => (origin, Problem::Unsupported),
                    Failure::Resource(e) => return Problem::Solver(e),
                    _ => return Problem::Solver(Error::InvalidHandle),
                };
                *self.span = origin.span;
                problem
            })?;
        self.tables.types = declarations;
        Ok(())
    }

    pub(super) fn constructor(
        &mut self,
        module: Option<&str>,
        name: &str,
    ) -> Result<Option<ResolvedConstructor>> {
        let Some((decl, id)) =
            find_constructor(self.tx, &self.context, &self.tables.types, module, name)?
        else {
            return Ok(None);
        };
        let (ty, payload) = decl.instantiate(self.tx, id)?;
        Ok(Some(ResolvedConstructor {
            id,
            ty,
            payload,
            alternatives: decl.constructors.len(),
        }))
    }

    pub(super) fn is_constructor(&mut self, name: &crate::Name) -> Result<bool> {
        Ok(find_constructor(
            self.tx,
            &self.context,
            &self.tables.types,
            name.module.as_ref().map(|m| m.value.as_str()),
            &name.member.value,
        )?
        .is_some())
    }

    pub(super) fn equality(&mut self) -> Result<()> {
        let local = self.tables.types.as_slice();
        let context = &self.context;
        if !self.tx.check_equality(|id, work| {
            for group in std::iter::once(local).chain(context.previous()) {
                crate::types::charge(work, 1)?;
                if let Some(decl) = group.get(id.ordinal() as usize).filter(|d| d.id == id) {
                    return Ok(Some(&decl.equality));
                }
            }
            if let Context::Phrase { previous, .. } = context {
                for group in previous.imported {
                    crate::types::charge(work, 1)?;
                    if let Some(decl) = group.get(id.ordinal() as usize).filter(|d| d.id == id) {
                        return Ok(Some(&decl.public_equality));
                    }
                }
            }
            let links = context.linked().unwrap_or_default();
            let imported = crate::analysis::linked_declaration(links, id, work)?;
            Ok(imported.map(|decl| &decl.public_equality))
        })? {
            return Err(Problem::Unsupported);
        }
        Ok(())
    }
}

impl Context<'_, '_> {
    fn previous(&self) -> impl Iterator<Item = &[TypeDeclaration]> {
        match self {
            Self::Phrase { previous, .. } => previous.types,
            _ => &[],
        }
        .iter()
        .rev()
        .map(Vec::as_slice)
    }

    fn groups(
        &self,
        tx: &mut Transaction<'_>,
        module: Option<&str>,
    ) -> std::result::Result<impl Iterator<Item = &[TypeDeclaration]>, Error> {
        let mut imported = None;
        if let Some(name) = module {
            for link in self.linked().unwrap_or_default() {
                tx.charge(1 + link.module.len())?;
                if name == link.module {
                    imported = link.types.direct.as_deref().map(Vec::as_slice);
                    break;
                }
            }
        }
        let unqualified = module.is_none();
        Ok(imported
            .into_iter()
            .chain(self.previous().take_while(move |_| unqualified)))
    }
}

pub(super) struct ResolvedConstructor {
    pub id: ConstructorId,
    pub ty: Ty,
    pub payload: Option<Ty>,
    pub alternatives: usize,
}

fn find_constructor<'a>(
    tx: &mut Transaction<'_>,
    context: &'a Context<'_, '_>,
    local: &'a [TypeDeclaration],
    module: Option<&str>,
    name: &str,
) -> Result<Option<(&'a TypeDeclaration, ConstructorId)>> {
    if !name.starts_with(|c: char| c.is_ascii_uppercase()) {
        return Ok(None);
    }
    for group in module
        .is_none()
        .then_some(local)
        .into_iter()
        .chain(context.groups(tx, module)?)
    {
        for decl in group {
            tx.charge(1)?;
            if module.is_some() && decl.visibility != TypeVisibility::Public {
                continue;
            }
            for ctor in &decl.constructors {
                tx.charge(1 + ctor.name.len())?;
                if ctor.name == name {
                    return Ok(Some((decl, ctor.id)));
                }
            }
        }
    }
    Ok(None)
}
