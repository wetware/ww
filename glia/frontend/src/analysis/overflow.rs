//! Optional diagnostics for closed integer expressions. No evaluation of calls,
//! effects, pattern matches or control flow. Every reference uses a binding ID.
use super::{Analysis, ArithmeticOperand, BindingKind};
use crate::numeric::{ArithmeticError, ArithmeticOp, Integer, IntegerKind, OverflowMode};
use crate::types::{charge, push, Error, Origin, Shape};
use crate::Expression;

/// Ordinary arithmetic wraps. This observation leaves the checked program intact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntegerOverflow {
    pub operator: Origin,
    pub operation: ArithmeticOp,
    pub wrapped: Integer,
}

impl Analysis<'_> {
    /// Collect statically evident wraps in the current file, including immutable
    /// aliases. Scratch storage is linear in file size and discarded on error.
    pub fn integer_overflows(&self, work: &mut u32) -> Result<Vec<IntegerOverflow>, Error> {
        let count = self.file().expression_count();
        charge(work, self.bindings().len())?;
        charge(work, count)?;
        let mut initializers = Vec::new();
        initializers
            .try_reserve_exact(self.bindings().len())
            .map_err(|_| Error::Allocation)?;
        initializers.resize(self.bindings().len(), None);
        let first = self.tables.first_binding;
        for (def, binding) in self.definitions() {
            if !def.recursive && matches!(binding.kind, BindingKind::Value | BindingKind::Alias(_))
            {
                initializers[binding.id.index as usize - first] = Some(def.body.index());
            }
        }
        // Local let nodes follow their bodies in the arena. Index the initializers
        // before walking uses. Product fields and parameters remain unknown.
        for expr in self.file().expressions() {
            if let Expression::Let(def, _) = expr.kind() {
                let fact = self.fact(expr).ok_or(Error::InvalidHandle)?;
                // A nullary constructor pattern tests its initializer without
                // introducing a binding. Its tail still participates below.
                if fact.constructor.is_some() {
                    continue;
                }
                let id = fact.binding.ok_or(Error::InvalidHandle)?;
                if !def.recursive && def.parameters.is_empty() {
                    initializers[id.index as usize - first] = Some(def.body.index());
                }
            }
        }

        charge(work, count)?;
        let mut values: Vec<Option<Integer>> = Vec::new();
        values
            .try_reserve_exact(count)
            .map_err(|_| Error::Allocation)?;
        let mut warnings = Vec::new();
        for expr in self.file().expressions() {
            let fact = self.fact(expr).ok_or(Error::InvalidHandle)?;
            let kind = |work: &mut u32| -> Result<IntegerKind, Error> {
                match self.graph().resolve(fact.judgment.ty, work)?.1 {
                    Shape::Integer(kind) => Ok(kind),
                    _ => Err(Error::InvalidHandle),
                }
            };
            let value = match expr.kind() {
                Expression::Integer(n) => Integer::I32(n).convert(kind(work)?),
                Expression::Magnitude {
                    negative,
                    magnitude: Some(n),
                } => Integer::from_magnitude(kind(work)?, negative, n),
                Expression::Name(_) if fact.reference.is_some() => {
                    let id = self
                        .graph()
                        .instance(fact.reference.ok_or(Error::InvalidHandle)?)?
                        .binding;
                    (id.index as usize)
                        .checked_sub(first)
                        .and_then(|slot| initializers.get(slot).copied().flatten())
                        .and_then(|body| values.get(body).copied().flatten())
                }
                Expression::Group(inner) | Expression::Let(_, inner) => values[inner.index()],
                Expression::Infix(..) | Expression::Negate(..) => {
                    let mut previous = None;
                    for step in self.arithmetic(expr).ok_or(Error::InvalidHandle)? {
                        charge(work, 1)?;
                        let left = match step.operand {
                            ArithmeticOperand::Expression(e) => values[e.index()],
                            ArithmeticOperand::Previous(_) => previous,
                        };
                        let Some(left) = left else { break };
                        let right = match step.right {
                            Some(e) => {
                                let Some(right) = values[e.index()] else {
                                    previous = None;
                                    break;
                                };
                                Some(right)
                            }
                            None => None,
                        };
                        let (kind, operation) = step.integer_operation(self.graph(), work)?;
                        if left.kind() != kind {
                            return Err(Error::InvalidHandle);
                        }
                        previous = match operation.eval(OverflowMode::Checked, left, right) {
                            Ok(value) => Some(value),
                            Err(ArithmeticError::Overflow) => {
                                let wrapped = operation
                                    .eval(OverflowMode::Wrap, left, right)
                                    .map_err(|_| Error::InvalidHandle)?;
                                push(
                                    &mut warnings,
                                    IntegerOverflow {
                                        operator: Origin {
                                            source: self.origin_source(),
                                            span: step.operator_span,
                                        },
                                        operation,
                                        wrapped,
                                    },
                                )?;
                                Some(wrapped)
                            }
                            Err(ArithmeticError::ZeroDivisor) => None,
                            Err(ArithmeticError::InvalidOperands) => {
                                return Err(Error::InvalidHandle)
                            }
                        };
                    }
                    previous
                }
                _ => None,
            };
            values.push(value);
        }
        Ok(warnings)
    }
}
