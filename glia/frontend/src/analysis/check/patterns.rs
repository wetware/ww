//! Type patterns against one checked value. No projection calls, synthetic
//! initializers or additional evaluation effects are introduced.
use super::*;
use crate::{Arms, Pattern, PatternKind as P};

impl<'f> Checker<'_, 'f, '_> {
    // All field schemes have the same exterior. Open one single-use mark
    // per named field before checking the RHS, then close in LIFO order.
    pub(super) fn pattern_marks(&mut self, root: Pattern<'f>) -> Result<Vec<Declaration>> {
        let mut first = root;
        while let P::Pair(left, _) = first.kind() {
            self.tx.charge(1)?;
            first = left;
        }
        let mut marks = Vec::new();
        for p in root.postorder_from(first) {
            self.tx.charge(1)?;
            match p.kind() {
                P::Bind(b) if b.value.is_some() => push(&mut marks, self.tx.declaration()?)?,
                P::Bind(_) | P::Pair(..) => (),
                _ => {
                    *self.span = p.span();
                    return Err(Problem::RefutablePattern);
                }
            }
        }
        Ok(marks)
    }

    pub(super) fn bind_pattern(
        &mut self,
        root: Pattern<'f>,
        value: Fact,
        mut marks: Option<Vec<Declaration>>,
    ) -> Result<Scope> {
        let mut pending = Vec::new();
        let mut names: Vec<(&crate::Binder, usize)> = Vec::new();
        push(&mut pending, (root, value.judgment.ty))?;
        while let Some((p, ty)) = pending.pop() {
            self.tx.charge(1)?;
            *self.span = p.span();
            match p.kind() {
                P::Bind(b) => {
                    if let Some(name) = &b.value {
                        // An unknown constructor cannot act as a catch-all.
                        if name.starts_with(|c: char| c.is_ascii_uppercase()) {
                            return Err(Problem::Unresolved);
                        }
                        for (earlier, _) in &names {
                            let other = earlier.value.as_ref().unwrap();
                            self.tx.charge(1)?;
                            if other.len() == name.len() {
                                self.tx.charge(name.len())?;
                                if name == other {
                                    return Err(Problem::DuplicateBinder);
                                }
                            }
                        }
                        push(&mut names, (b, p.index()))?;
                    }
                }
                P::Cons(_, _) | P::EmptyList => {
                    let element = match self.tx.pattern_shape(ty)? {
                        Shape::List(t) => t,
                        _ => {
                            let t = self.tx.alloc(Shape::Variable)?;
                            let list = self.tx.alloc(Shape::List(t))?;
                            self.tx.unify(list, ty, self.origin(p.span()))?;
                            t
                        }
                    };
                    if let P::Cons(head, tail) = p.kind() {
                        // The remaining suffix has the subject's exact type.
                        push(&mut pending, (tail, ty))?;
                        push(&mut pending, (head, element))?;
                    }
                }
                P::Pair(x, y) => {
                    let (left, right) = match self.tx.pattern_shape(ty)? {
                        Shape::Pair(l, r) => (l, r),
                        _ => {
                            let l = self.tx.alloc(Shape::Variable)?;
                            let r = self.tx.alloc(Shape::Variable)?;
                            let pair = self.tx.alloc(Shape::Pair(l, r))?;
                            self.tx.unify(pair, ty, self.origin(p.span()))?;
                            (l, r)
                        }
                    };
                    push(&mut pending, (y, right))?;
                    push(&mut pending, (x, left))?;
                }
                P::Some(_) | P::None => {
                    let arg = match self.tx.pattern_shape(ty)? {
                        Shape::Option(t) => t,
                        _ => {
                            let t = self.tx.alloc(Shape::Variable)?;
                            let option = self.tx.alloc(Shape::Option(t))?;
                            self.tx.unify(option, ty, self.origin(p.span()))?;
                            t
                        }
                    };
                    if let P::Some(x) = p.kind() {
                        push(&mut pending, (x, arg))?;
                    }
                }
                P::Bool(_) => {
                    let boolean = self.tx.alloc(Shape::Bool)?;
                    self.tx.unify(boolean, ty, self.origin(p.span()))?;
                }
            }
            self.tables.patterns[p.index()] = Some(super::super::PatternFact {
                ty,
                binding: None,
                arm_effect: None,
            });
        }
        // Finish matching before freezing anything. A later component
        // can refine a variable shared with an earlier one.
        let mut scope = value.scope;
        for (binder, index) in names {
            let start = self.allocated();
            let ty = self.tables.patterns[index].unwrap().ty;
            let (mark, kind) = match &mut marks {
                Some(ms) => (
                    ms.pop().ok_or(Error::InvalidHandle)?,
                    if value.nonexpansive() {
                        Initializer::NonexpansivePattern
                    } else {
                        Initializer::Other
                    },
                ),
                // A case binds part of one scrutinee instance, never a new scheme.
                None => (self.tx.declaration()?, Initializer::Other),
            };
            let id = self.tx.freeze(
                mark,
                kind,
                Judgment {
                    ty,
                    evaluation: self.empty,
                },
                self.origin(binder.span.clone()),
            )?;
            self.record(id, binder, scope, BindingKind::Value, false, start)?;
            self.tables.patterns[index].as_mut().unwrap().binding = Some(id);
            scope = Some(id);
        }
        Ok(scope)
    }

    pub(super) fn match_arm(
        &mut self,
        expr: Expr<'f>,
        index: usize,
        prefix: Option<JoinOperand>,
    ) -> Result<Option<Fact>> {
        let Expression::Match(value, arms) = expr.kind() else {
            unreachable!()
        };
        let subject = self.fact(value);
        let mut effect = subject.effect;
        if let Some(prefix) = prefix {
            let first = self.fact(arms.get(0).unwrap().1);
            let (root, body) = arms.get(index - 1).unwrap();
            let arm = if index == 1 {
                first
            } else {
                self.operand(body, first.judgment.ty)?
            };
            *self.span = expr.span();
            let last = index == arms.iter().len();
            let end = if last {
                expr.span().end
            } else {
                body.span().end
            };
            effect = self.join(prefix, arm.effect, self.origin(expr.span().start..end))?;
            self.tables.patterns[root.index()]
                .as_mut()
                .unwrap()
                .arm_effect = Some(effect);
            if last {
                exhaustive(self.tx, arms)?;
                return Ok(Some(Fact::new(subject.scope, first.judgment.ty, effect)));
            }
        }
        let (pattern, body) = arms.get(index).unwrap();
        let scope = self.bind_pattern(pattern, subject, None)?;
        push(&mut self.tasks, Task::Match(expr, index + 1, Some(effect)))?;
        push(&mut self.tasks, Task::Eval(body, scope, Position::Ordinary))?;
        Ok(None)
    }
}

// Rows are conjunctions of remaining pattern tests, with the next column
// at the end. None denotes a wildcard, including an ordinary binder.
type RowTests<'a> = Vec<Option<Pattern<'a>>>;
fn test(p: Pattern<'_>) -> Option<Pattern<'_>> {
    (!matches!(p.kind(), P::Bind(_))).then_some(p)
}

// Each matrix must cover its entire remaining domain. Only split on an
// observed constructor. This also handles correlated tests across fields.
// Use an explicit stack and charge even unsuccessful splits and row copies.
fn exhaustive(tx: &mut Transaction<'_>, arms: Arms<'_>) -> Result<()> {
    let mut pending = Vec::new();
    let mut initial: Vec<RowTests<'_>> = Vec::new();
    for (p, _) in arms.iter() {
        tx.charge(1)?;
        let mut row = Vec::new();
        push(&mut row, test(p))?;
        push(&mut initial, row)?;
    }
    push(&mut pending, initial)?;
    while let Some(mut rows) = pending.pop() {
        if rows.is_empty() {
            return Err(Problem::NonExhaustive);
        }
        // A row of binders covers the rest of this domain, even if
        // subsequent arms inspect many independent fields.
        let mut covered = false;
        for row in &rows {
            let mut any = false;
            for cell in row.iter().rev() {
                tx.charge(1)?;
                if cell.is_some() {
                    any = true;
                    break;
                }
            }
            if !any {
                covered = true;
                break;
            }
        }
        if covered {
            continue;
        }
        tx.charge(rows.len())?;
        let head = rows.iter().find_map(|r| r.last().copied().flatten());
        let Some(head) = head else {
            for r in &mut rows {
                r.pop();
            }
            push(&mut pending, rows)?;
            continue;
        };
        // Type checking guarantees every constructor in a column belongs
        // to the same family. Products have just one constructor.
        let pair = matches!(head.kind(), P::Pair(..));
        // The second alternative exposes zero fields for true, one
        // for Some and two for cons. A wildcard covers every such field.
        let fields = match head.kind() {
            P::None | P::Some(_) => 1,
            P::EmptyList | P::Cons(..) => 2,
            P::Pair(..) | P::Bool(_) => 0,
            P::Bind(_) => unreachable!(),
        };
        let mut left = Vec::new();
        let mut right = Vec::new();
        for mut row in rows {
            match row.pop().unwrap().map(Pattern::kind) {
                Some(P::Pair(a, b)) => {
                    push(&mut row, test(b))?;
                    push(&mut row, test(a))?;
                    push(&mut left, row)?;
                }
                Some(P::Some(child)) => {
                    push(&mut row, test(child))?;
                    push(&mut right, row)?;
                }
                Some(P::Cons(head, tail)) => {
                    push(&mut row, test(tail))?;
                    push(&mut row, test(head))?;
                    push(&mut right, row)?;
                }
                Some(P::EmptyList | P::None | P::Bool(false)) => push(&mut left, row)?,
                Some(P::Bool(true)) => push(&mut right, row)?,
                None if pair => {
                    push(&mut row, None)?;
                    push(&mut row, None)?;
                    push(&mut left, row)?;
                }
                None => {
                    tx.charge(row.len() + 1 + fields)?;
                    let mut copy = Vec::new();
                    copy.try_reserve_exact(row.len() + fields)
                        .map_err(|_| Error::Allocation)?;
                    copy.extend_from_slice(&row);
                    copy.resize(row.len() + fields, None);
                    push(&mut right, copy)?;
                    push(&mut left, row)?;
                }
                Some(P::Bind(_)) => unreachable!(),
            }
        }
        if !pair {
            push(&mut pending, right)?;
        }
        push(&mut pending, left)?;
    }
    Ok(())
}
