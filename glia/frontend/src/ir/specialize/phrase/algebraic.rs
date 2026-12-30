//! Serialize the planner's pattern tree in preorder. Parents always precede
//! projections, so a failed tag test never inspects an inactive payload.
use super::super::{PatternId, PatternPlanKind};
use super::*;
use crate::types::ConstructorId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Test {
    Bind(Option<BindingId>),
    Bool(bool),
    Tuple(u32),
    Constructor(ConstructorId),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Pattern {
    /// None selects the subject. Otherwise (parent pattern index, field
    /// ordinal) projects a tuple field or the active payload (ordinal zero).
    pub projection: Option<(usize, u32)>,
    pub test: Test,
    pub ty: TypeId,
    pub origin: Origin,
}

#[derive(Default)]
pub(super) struct Arms {
    previous: Option<usize>,
    exits: Vec<usize>,
}

impl Output {
    fn pattern(&mut self, planner: &mut Planner<'_, '_>, root: PatternId) -> Result<Kind, Failure> {
        let start = self.patterns.len();
        let mut pending = Vec::new();
        planner.budget.push(&mut pending, (root, None))?;
        while let Some((id, projection)) = pending.pop() {
            let plan = &planner.patterns[id.0 as usize];
            let ir = planner.program.pattern(plan.source);
            let parent = self.patterns.len();
            let mut project = |child, field| {
                planner.budget.pending(0, pending.len())?;
                planner
                    .budget
                    .push(&mut pending, (child, Some((parent, field))))
            };
            let test = match plan.kind {
                PatternPlanKind::Bind { .. } => Test::Bind(ir.binding),
                PatternPlanKind::Bool(expected) => Test::Bool(expected),
                PatternPlanKind::Constructor(id, payload) => {
                    if let Some(child) = payload {
                        project(child, 0)?;
                    }
                    Test::Constructor(id)
                }
                PatternPlanKind::Pair(left, right) => {
                    project(right, 1)?;
                    project(left, 0)?;
                    Test::Tuple(2)
                }
                PatternPlanKind::Tuple { start, len } => {
                    let children = &planner.pattern_fields[start as usize..][..len as usize];
                    for (i, &child) in children.iter().enumerate().rev() {
                        project(child, i as u32)?;
                    }
                    Test::Tuple(len)
                }
                _ => return Err(planner.unsupported(&ir.span)),
            };
            let origin = planner.origin(&ir.span);
            let ty = planner.type_id(ir.ty, &[], &ir.span)?;
            planner.budget.push(
                &mut self.patterns,
                Pattern {
                    projection,
                    test,
                    ty,
                    origin,
                },
            )?;
        }
        Ok(Kind::Try {
            start,
            end: self.patterns.len(),
            otherwise: None,
        })
    }

    pub(super) fn algebraic<'p>(
        &mut self,
        planner: &mut Planner<'p, '_>,
        action: Action<'p>,
    ) -> Result<(), Failure> {
        let pc = self.operations.len();
        let (node, kind) = match action {
            // Operands stay on the owned stack through the first successful arm.
            Action::SaveLeft(_) | Action::TempStore(_) => return Ok(()),
            Action::FinishPair(node, _) => (node, Kind::Tuple(2)),
            Action::Tuple(node, kind) => {
                let Op::Tuple { len, .. } = node.op else {
                    return Err(Failure::InconsistentAnalysis);
                };
                if !matches!(kind.key(&planner.types), super::super::TypeKey::Tuple(seq) if planner.types.sequence(seq).len() == len as usize)
                {
                    return Err(Failure::InconsistentAnalysis);
                }
                (node, Kind::Tuple(len))
            }
            Action::Constructor(node, kind, &id, child) => {
                if !matches!(kind.key(&planner.types), TypeKey::Nominal(seq) if planner.types.declaration(seq) == Some(id.declaration()))
                {
                    return Err(Failure::InconsistentAnalysis);
                }
                (
                    node,
                    Kind::Construct {
                        id,
                        payload: child.is_some(),
                    },
                )
            }
            Action::PatternBind { node, pattern, .. } => (node, self.pattern(planner, pattern)?),
            Action::MatchStart { .. } => {
                planner.budget.pending(0, self.matches.len())?;
                return planner.budget.push(&mut self.matches, Arms::default());
            }
            Action::MatchArmStart {
                node, pattern, arm, ..
            } => {
                let Op::Match {
                    arms_start,
                    arms_len,
                    ..
                } = node.op
                else {
                    return Err(Failure::InconsistentAnalysis);
                };
                let arms = self
                    .matches
                    .last_mut()
                    .ok_or(Failure::InconsistentAnalysis)?;
                if let Some(at) = arms.previous.replace(pc) {
                    let Kind::Try { otherwise, .. } = &mut self.operations[at].kind else {
                        return Err(Failure::InconsistentAnalysis);
                    };
                    *otherwise = Some(pc);
                }
                let arm = planner.program.match_arms(arms_start, arms_len)[arm as usize];
                planner.budget.push(
                    &mut self.controls,
                    Control {
                        operation: pc,
                        effect: arm.effect,
                        prefix: None,
                        operator: None,
                    },
                )?;
                (node, self.pattern(planner, pattern)?)
            }
            Action::MatchArmEnd { node, .. } => {
                let arms = self
                    .matches
                    .last_mut()
                    .ok_or(Failure::InconsistentAnalysis)?;
                planner.budget.push(&mut arms.exits, pc)?;
                (node, Kind::Jump(0))
            }
            Action::MatchEnd { .. } => {
                let arms = self.matches.pop().ok_or(Failure::InconsistentAnalysis)?;
                planner.budget.charge(arms.exits.len())?;
                for at in arms.exits {
                    self.operations[at].kind = Kind::Jump(pc);
                }
                return Ok(());
            }
            _ => return Err(Failure::InconsistentAnalysis),
        };
        let origin = planner.origin(&node.span);
        if !planner.budget.algebraic {
            return Err(Failure::Unsupported(origin));
        }
        planner.budget.push(
            &mut self.operations,
            Operation {
                kind,
                origin,
                result: node.judgment,
                arithmetic: None,
            },
        )
    }
}
