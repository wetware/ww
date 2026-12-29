//! Follow checked edges only. Each module is visited in reverse dependency
//! order for discovery, then emitted in dependency order for initialization.
use super::{charge, push, reserve, Analysis, BindingId, BindingKind, Builder, Failure, Program};
use crate::ir::Import;
use crate::types::{Error, Origin};
use crate::{Expr, Expression, Span};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

#[derive(Default)]
pub(super) struct Selection {
    pub owner: u32,
    pub imports: HashMap<BindingId, Import>,
    pub uses: Vec<(BindingId, super::AliasUse)>,
    pub roots: HashSet<BindingId>,
    ranges: Vec<Range<usize>>,
    pending: Vec<BindingId>,
}

fn invalid(a: &Analysis<'_>, span: Span) -> Failure {
    Failure::InconsistentAnalysis(Origin {
        source: a.source_key(),
        span,
    })
}

impl Selection {
    pub(super) fn expression_count(&self) -> usize {
        self.ranges.iter().map(|r| r.len()).sum()
    }
    fn include(&mut self, work: &mut u32, id: BindingId) -> Result<(), Failure> {
        charge(work, 1)?;
        if self.roots.contains(&id) {
            return Ok(());
        }
        if self.roots.len() == self.roots.capacity() {
            charge(work, self.roots.len())?;
        }
        self.roots.try_reserve(1).map_err(|_| Failure::Allocation)?;
        self.roots.insert(id);
        push(work, &mut self.pending, id)
    }
}

// Top-level bodies occupy disjoint postorder intervals. Find the original
// interval from the validated binder site without indexing by an external ID.
fn interval(
    a: &Analysis<'_>,
    id: BindingId,
    work: &mut u32,
) -> Result<Option<Range<usize>>, Failure> {
    let binding = a.binding(id).ok_or_else(|| invalid(a, 0..0))?;
    let at = |i| {
        a.file()
            .definitions()
            .nth(i)
            .ok_or_else(|| invalid(a, binding.span.clone()))
    };
    let (mut lo, mut hi) = (0, a.file().definitions().len());
    while lo < hi {
        charge(work, 1)?;
        let mid = lo + (hi - lo) / 2;
        let def = at(mid)?;
        match def.binder.span.start.cmp(&binding.span.start) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                if def.binder.span != binding.span {
                    return Err(invalid(a, binding.span.clone()));
                }
                let start = if mid == 0 {
                    0
                } else {
                    at(mid - 1)?.body.index() + 1
                };
                return Ok(Some(start..def.body.index() + 1));
            }
        }
    }
    // A reference to a lexical binding is already inside this body.
    Ok(None)
}

pub(super) fn expressions<'a, 'b, 's: 'a>(
    a: &'a Analysis<'s>,
    selected: Option<&'b Selection>,
) -> impl Iterator<Item = Expr<'a>> + use<'a, 'b, 's> {
    let whole = (selected.is_none()).then(|| 0..a.file().expression_count());
    let ranges = selected.map_or(&[][..], |s| s.ranges.as_slice());
    whole
        .into_iter()
        .chain(ranges.iter().cloned())
        .flat_map(move |r| a.file().expressions().skip(r.start).take(r.len()))
}

fn discover(
    root: &Analysis<'_>,
    a: &Analysis<'_>,
    current: &mut Selection,
    earlier: &mut [Selection],
    work: &mut u32,
) -> Result<(), Failure> {
    // Preserve all command admission checks, including unused primitive aliases.
    // In producers retain all value initializers, even discarded computations.
    charge(work, a.bindings().len())?;
    for (_, binding) in a.definitions() {
        if current.owner == 0 || binding.kind == BindingKind::Value {
            current.include(work, binding.id)?;
        }
    }
    while let Some(id) = current.pending.pop() {
        let Some(range) = interval(a, id, work)? else {
            continue;
        };
        charge(work, range.len())?;
        for expr in a.file().expressions().skip(range.start).take(range.len()) {
            let Expression::Name(name) = expr.kind() else {
                continue;
            };
            let Some(reference) = a.fact(expr).and_then(|f| f.reference) else {
                continue;
            };
            let instance = a
                .graph()
                .instance(reference)
                .map_err(|_| invalid(a, expr.span()))?;
            let binding = instance.binding;
            if let Some(local) = a.binding(binding) {
                if !matches!(local.kind, BindingKind::Parameter) {
                    current.include(work, binding)?;
                }
                continue;
            }
            if name.module.is_none() || current.imports.contains_key(&binding) {
                continue;
            }
            let resolved = root.resolve_import(a, binding, work).map_err(|e| match e {
                crate::analysis::Failure::Resource(Error::WorkLimit) => Failure::WorkLimit,
                crate::analysis::Failure::Resource(Error::Allocation) => Failure::Allocation,
                _ => invalid(a, expr.span()),
            })?;
            let Some(target) = resolved else { continue };
            charge(work, root.dependencies().len())?;
            let index = root
                .dependencies()
                .iter()
                .position(|p| std::ptr::eq(p, target.analysis))
                .ok_or_else(|| invalid(a, expr.span()))?;
            let producer = earlier
                .get_mut(index)
                .ok_or_else(|| invalid(a, expr.span()))?;
            producer.include(work, target.binding)?;
            let imports = &mut current.imports;
            if imports.len() == imports.capacity() {
                charge(work, imports.len())?;
            }
            imports.try_reserve(1).map_err(|_| Failure::Allocation)?;
            imports.insert(
                binding,
                Import {
                    owner: producer.owner,
                    binding: target.binding,
                },
            );
        }
        push(work, &mut current.ranges, range)?;
    }
    let n = current.ranges.len();
    charge(
        work,
        n.saturating_mul((usize::BITS - n.leading_zeros()) as usize),
    )?;
    current.ranges.sort_unstable_by_key(|r| r.start);
    Ok(())
}

pub(super) fn build<'a>(root: &'a Analysis<'_>, work: &mut u32) -> Result<Program<'a>, Failure> {
    let deps = root.dependencies();
    charge(work, deps.len() + 1)?;
    let mut selected = reserve(deps.len() + 1)?;
    for index in 0..=deps.len() {
        let owner = if index == deps.len() {
            0
        } else {
            index as u32 + 1
        };
        selected.push(Selection {
            owner,
            ..Selection::default()
        });
    }
    // Build consumers first to propagate direct call sites through imported
    // aliases. An import can only add work to an earlier dependency.
    let mut lower = |a: &'a Analysis<'_>| {
        let mut unit = selected.pop().ok_or_else(|| invalid(a, 0..0))?;
        discover(root, a, &mut unit, &mut selected, work)?;
        Builder::new(a, work).build(Some(unit), &mut selected)
    };
    let mut program = lower(root)?;
    let mut modules = reserve(deps.len())?;
    for a in deps.iter().rev() {
        let module = lower(a)?;
        // Keep the original consumer-first diagnostic, although execution
        // visits initializers in the opposite order.
        if program.algebraic.first_site.is_none() {
            program.algebraic.first_site = module.algebraic.first_site.clone();
        }
        modules.push(module);
    }
    modules.reverse();
    program.modules = modules;
    Ok(program)
}
