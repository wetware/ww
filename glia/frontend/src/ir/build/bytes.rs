//! Admission of the image's byte declarations. Keep the original checker
//! records. No runtime representation or effect assignment is chosen here.
use super::{charge, index};
use crate::analysis::{Analysis, Application, BindingKind, OperationId, Ordinary, OrdinaryKind};
use crate::ir::{sites, ByteOperation, Failure, Id, Node, Op, Stage};
use crate::source::scheme_matches;
use crate::types::{BindingId, Error, Graph, Join, JoinOperand, JoinSource, Judgment, Origin};
use crate::{Expr, Name, Parameter};

// Each vector is bounded by the number of source expressions. Prepay a
// possible relocation of all existing elements as well as the new entry.
pub(super) fn append<T>(v: &mut Vec<T>, entry: T, work: &mut u32) -> Result<(), Failure> {
    charge(
        work,
        if v.len() == v.capacity() {
            v.len() + 1
        } else {
            1
        },
    )?;
    v.try_reserve(1).map_err(|_| Failure::Allocation)?;
    v.push(entry);
    Ok(())
}

pub(super) fn ordinary<'a>(a: &'a Analysis<'_>, id: BindingId) -> Option<Ordinary<'a>> {
    let d = a.ordinary(id)?;
    let valid = if let Some(sources) = a.sources() {
        let (namespace, member) = d.kind.name();
        d.origin.source != a.source_key()
            && sources
                .get(d.origin.source)
                .is_some_and(|source| source.module.is_none())
            && a.source_text(d.origin)
                .is_some_and(|text| scheme_matches(text, namespace, member))
    } else {
        a.source_key() != sites::ORDINARY_REVISION
            && sites::declarations()
                .iter()
                .any(|site| site.kind == d.kind && &site.origin == d.origin)
    };
    valid.then_some(d)
}

fn join<'a>(graph: &'a Graph, effect: JoinOperand, site: &Origin) -> Option<&'a Join> {
    let JoinSource::Join { index, .. } = effect.source() else {
        return None;
    };
    graph
        .joins()
        .get(index as usize)
        .filter(|j| j.result == effect && j.origin == *site)
}

// Verify the fixed profile once, on its first use. Later occurrences need
// only exact IDs from the same Analysis, even on a different spelling site.
pub(super) struct Operations {
    read: OperationId,
    write: OperationId,
    write_string: Option<OperationId>,
    revision: u32,
}

impl Operations {
    pub(super) fn select(a: &Analysis<'_>, site: Origin, work: &mut u32) -> Result<Self, Failure> {
        let invalid = || Failure::InconsistentAnalysis(site.clone());
        let prelude = a.prelude().ok_or_else(invalid)?;
        let (extended, expected) = if let Some(sources) = a.sources() {
            if prelude.revision == a.source_key()
                || sources
                    .get(prelude.revision)
                    .is_none_or(|source| source.module.is_some())
            {
                return Err(Failure::Unsupported(site));
            }
            if prelude.source == sites::OPERATIONS.source {
                (true, sites::OPERATIONS)
            } else if prelude.source == sites::BYTE_OPERATIONS.source {
                (false, sites::BYTE_OPERATIONS)
            } else {
                return Err(Failure::Unsupported(site));
            }
        } else {
            let extended = prelude.revision == sites::OPERATIONS.revision;
            let expected = if extended {
                sites::OPERATIONS
            } else {
                sites::BYTE_OPERATIONS
            };
            if prelude.revision != expected.revision
                || a.source_key() == expected.revision
                || prelude.source.len() != expected.source.len()
            {
                return Err(Failure::Unsupported(site));
            }
            (extended, expected)
        };
        charge(work, expected.source.len())?;
        if prelude.source != expected.source {
            return Err(Failure::Unsupported(site));
        }
        let mut ops = a.operations();
        let (read, _) = ops.next().ok_or_else(invalid)?;
        let (write, _) = ops.next().ok_or_else(invalid)?;
        let write_string = ops.next().map(|(id, _)| id);
        if write_string.is_some() != extended || ops.next().is_some() {
            return Err(invalid());
        }
        Ok(Self {
            read,
            write,
            write_string,
            revision: prelude.revision,
        })
    }

    pub(super) fn perform<'a>(
        &self,
        a: &'a Analysis<'_>,
        expr: Expr<'_>,
        name: &Name,
        arg: Expr<'_>,
        result: Judgment,
    ) -> Result<Op<'a>, Failure> {
        let site = Origin {
            source: a.source_key(),
            span: expr.span(),
        };
        let invalid = || Failure::InconsistentAnalysis(site.clone());
        let occurrence = a.performed(expr).ok_or_else(invalid)?;
        let signature = a.operation(occurrence.declaration).ok_or_else(invalid)?;
        let operation = if occurrence.declaration == self.read {
            ByteOperation::Read
        } else if occurrence.declaration == self.write {
            ByteOperation::Write
        } else if Some(occurrence.declaration) == self.write_string {
            ByteOperation::WriteString
        } else {
            return Err(invalid());
        };
        let ordered = join(a.graph(), occurrence.effect, &site).ok_or_else(invalid)?;
        if name.module.as_ref().map(|m| &m.value)
            != signature.name.module.as_ref().map(|m| &m.value)
            || name.member.value != signature.name.member.value
            || occurrence.span != site.span
            || occurrence.result != result
            || occurrence.argument != a.fact(arg).ok_or_else(invalid)?.judgment
            || ordered.left.row() != occurrence.argument.evaluation
            || ordered.right != occurrence.declared.into()
            || ordered.result.row() != result.evaluation
        {
            return Err(invalid());
        }
        Ok(Op::Perform {
            argument: index(arg),
            occurrence,
            signature,
            revision: self.revision,
            operation,
        })
    }
}

pub(super) fn callback<'a>(
    a: &'a Analysis<'_>,
    expr: Expr<'_>,
    params: &'a [Parameter],
    body: Expr<'_>,
) -> Result<Op<'a>, Failure> {
    let site = Origin {
        source: a.source_key(),
        span: expr.span(),
    };
    let [param] = params else {
        return Err(Failure::Unsupported(site));
    };
    let Some([formal]) = a.literal_parameters(expr) else {
        return Err(Failure::InconsistentAnalysis(site));
    };
    let span = match (param, formal.binding) {
        (Parameter::Unit(span), None) => span,
        (Parameter::Bind(b), Some(id)) => {
            let Some(binding) = a.binding(id) else {
                return Err(Failure::InconsistentAnalysis(site));
            };
            let Ok((judgment, origin, None)) = a.graph().initializer(id) else {
                return Err(Failure::InconsistentAnalysis(site));
            };
            if binding.kind != BindingKind::Parameter
                || binding.span != b.span
                || origin.source != a.source_key()
                || origin.span != b.span
                || judgment.ty != formal.ty
            {
                return Err(Failure::InconsistentAnalysis(site));
            }
            &b.span
        }
        _ => return Err(Failure::InconsistentAnalysis(site)),
    };
    Ok(Op::Callback {
        formal,
        span,
        body: index(body),
    })
}

pub(super) fn ungroup(nodes: &[Node<'_>], mut id: Id, work: &mut u32) -> Result<Id, Failure> {
    while let Op::Group(next) = nodes[id.0].op {
        charge(work, 1)?;
        id = next;
    }
    Ok(id)
}

pub(super) fn fold<'a>(
    a: &'a Analysis<'_>,
    expr: Expr<'_>,
    callee: Expr<'_>,
    nodes: &[Node<'a>],
    mut stages: impl Iterator<Item = (Expr<'a>, &'a Application)>,
    work: &mut u32,
) -> Result<(BindingId, [Stage<'a>; 3]), Failure> {
    let site = Origin {
        source: a.source_key(),
        span: expr.span(),
    };
    let invalid = || Failure::InconsistentAnalysis(site.clone());
    let name = ungroup(nodes, index(callee), work)?;
    let instance = match nodes[name.0].op {
        Op::Ordinary { instance, .. } | Op::Reference(instance) => instance,
        _ => return Err(Failure::Unsupported(site)),
    };
    // The checked correspondence already knows the original declaration
    // through any number of aliases. Do not walk the chain per invocation.
    let declaration = a
        .graph()
        .correspondence(instance.id, work)
        .map_err(|e| match e {
            Error::WorkLimit => Failure::WorkLimit,
            _ => invalid(),
        })?
        .declaration();
    if !matches!(ordinary(a, declaration), Some(d) if d.kind == OrdinaryKind::OptionFold) {
        return Err(Failure::Unsupported(site));
    }
    charge(work, 3)?;
    let mut prior = nodes[callee.index()].judgment;
    let mut previous = None;
    let mut next = || {
        let (arg, call) = stages.next().ok_or_else(invalid)?;
        let prefix = Origin {
            source: a.source_key(),
            span: site.span.start..arg.span().end,
        };
        let invoke = join(a.graph(), call.effect, &prefix).ok_or_else(invalid)?;
        let args = join(a.graph(), invoke.left, &prefix).ok_or_else(invalid)?;
        if call.span != prefix.span
            || call.callee != prior
            || call.argument != nodes[arg.index()].judgment
            || call.result.evaluation != call.effect.row()
            || args.left.row() != prior.evaluation
            || args.right.row() != call.argument.evaluation
            || previous.is_some_and(|p| p != args.left)
            || invoke.right.row() != call.latent
            || invoke.right.source()
                != if previous.is_none() {
                    JoinSource::Call(instance.id)
                } else {
                    JoinSource::Row
                }
        {
            return Err(invalid());
        }
        previous = Some(call.effect);
        prior = call.result;
        Ok(Stage {
            argument: index(arg),
            call,
        })
    };
    let calls = [next()?, next()?, next()?];
    if prior != a.fact(expr).ok_or_else(invalid)?.judgment {
        return Err(invalid());
    }
    Ok((declaration, calls))
}
