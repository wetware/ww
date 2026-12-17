//! Finite first-command types. A transaction refines a shared graph.
//! Only commit after checking the entire batch. Success is conditional
//! on the row equations in [`Graph::constraints`].
use crate::Span;
use std::sync::atomic::{AtomicU32, Ordering};

/// Implementation budget for the graph, independent of source nesting.
pub const MAX_NODES: usize = 1 << 17;

/// Stable across commits. Equality compares handles, not resolved types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ty {
    index: u32,
    birth: u32,
}

/// Identity in the checker's row table. No identity denotes purity by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Judgment {
    pub ty: Ty,
    pub evaluation: Row,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Variable,
    Unit,
    I32,
    Byte,
    Option(Ty),
    Pair(Ty),
    Arrow {
        argument: Ty,
        latent: Row,
        result: Ty,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Constructor {
    Unit,
    I32,
    Byte,
    Option,
    Pair,
    Function,
}

impl Shape {
    fn constructor(self) -> Constructor {
        match self {
            Self::Variable => unreachable!("variable handled before decomposition"),
            Self::Unit => Constructor::Unit,
            Self::I32 => Constructor::I32,
            Self::Byte => Constructor::Byte,
            Self::Option(_) => Constructor::Option,
            Self::Pair(_) => Constructor::Pair,
            Self::Arrow { .. } => Constructor::Function,
        }
    }
}

/// Attach the checker's source span at the call site. Errors never own a graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Mismatch {
        expected: Constructor,
        actual: Constructor,
    },
    InfiniteType,
    NodeLimit,
    WorkLimit,
    Allocation,
    IdentityLimit,
    InvalidHandle,
}

/// An obligation for the row solver, not a proof of row equality.
#[derive(Debug, PartialEq, Eq)]
pub struct RowEquality {
    pub left: Row,
    pub right: Row,
    pub span: Span,
}

#[derive(Clone, Copy)]
struct Node {
    parent: Ty,
    rank: u8,
    shape: Shape,
    birth: u32,
    // Traversal scratch only. Even values mark active nodes, odd finished.
    visit: u64,
}

#[derive(Default)]
pub struct Graph {
    nodes: Vec<Node>,
    constraints: Vec<RowEquality>,
    epoch: u64,
}

impl Graph {
    pub fn constraints(&self) -> &[RowEquality] {
        &self.constraints
    }

    /// The caller supplies one cumulative work allowance for the batch.
    /// Dropping the transaction without committing restores the graph.
    pub fn begin(&mut self, work: u32) -> Result<Transaction<'_>, Error> {
        // Never recycle a handle from a failed transaction, even if its slot
        // is reused. One stamp per batch, shared across graph instances.
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let birth = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Error::IdentityLimit)?;
        Ok(Transaction {
            birth,
            work,
            start: self.nodes.len(),
            rows: self.constraints.len(),
            graph: self,
            trail: Vec::new(),
            equations: Vec::new(),
            visits: Vec::new(),
            failure: None,
        })
    }
}

struct Undo {
    child: Ty,
    root: Ty,
    rank: u8,
    shape: Shape,
}

pub struct Transaction<'a> {
    graph: &'a mut Graph,
    start: usize,
    rows: usize,
    birth: u32,
    work: u32,
    failure: Option<Error>,
    trail: Vec<Undo>,
    equations: Vec<(Ty, Ty)>,
    visits: Vec<(Ty, bool)>,
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        for undo in self.trail.drain(..).rev() {
            self.graph.nodes[undo.child.index as usize].parent = undo.child;
            let root = &mut self.graph.nodes[undo.root.index as usize];
            root.rank = undo.rank;
            root.shape = undo.shape;
        }
        self.graph.nodes.truncate(self.start);
        self.graph.constraints.truncate(self.rows);
    }
}

fn push<T>(v: &mut Vec<T>, item: T) -> Result<(), Error> {
    v.try_reserve(1).map_err(|_| Error::Allocation)?;
    v.push(item);
    Ok(())
}

impl Transaction<'_> {
    pub fn remaining(&self) -> u32 {
        self.work
    }

    pub fn constraints(&self) -> &[RowEquality] {
        &self.graph.constraints[self.rows..]
    }

    /// An ignored failure still aborts the whole batch.
    pub fn commit(mut self) -> Result<(), Error> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        self.trail.clear();
        self.start = self.graph.nodes.len();
        self.rows = self.graph.constraints.len();
        Ok(())
    }

    fn attempt<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let result = f(self);
        self.failure = result.as_ref().err().copied();
        result
    }

    fn step(&mut self) -> Result<(), Error> {
        self.work = self.work.checked_sub(1).ok_or(Error::WorkLimit)?;
        Ok(())
    }

    fn node(&self, id: Ty) -> Result<Node, Error> {
        self.graph
            .nodes
            .get(id.index as usize)
            .copied()
            .filter(|node| node.birth == id.birth)
            .ok_or(Error::InvalidHandle)
    }

    pub fn alloc(&mut self, shape: Shape) -> Result<Ty, Error> {
        self.attempt(|tx| {
            tx.step()?;
            match shape {
                Shape::Option(t) | Shape::Pair(t) => {
                    tx.node(t)?;
                }
                Shape::Arrow {
                    argument, result, ..
                } => {
                    tx.node(argument)?;
                    tx.node(result)?;
                }
                _ => {}
            }
            if tx.graph.nodes.len() == MAX_NODES {
                return Err(Error::NodeLimit);
            }
            let id = Ty {
                index: tx.graph.nodes.len() as u32,
                birth: tx.birth,
            };
            push(
                &mut tx.graph.nodes,
                Node {
                    parent: id,
                    rank: 0,
                    shape,
                    birth: tx.birth,
                    visit: 0,
                },
            )?;
            Ok(id)
        })
    }

    pub fn resolve(&mut self, ty: Ty) -> Result<(Ty, Shape), Error> {
        self.attempt(|tx| tx.find(ty).map(|(root, node)| (root, node.shape)))
    }

    // Rank bounds the path without destructive compression.
    fn find(&mut self, mut id: Ty) -> Result<(Ty, Node), Error> {
        loop {
            self.step()?;
            let node = self.node(id)?;
            if node.parent == id {
                return Ok((id, node));
            }
            id = node.parent;
        }
    }

    /// Unify the value types. Preserve every nontrivial latent row equation
    /// at the supplied source span. Never compare expression evaluation rows.
    pub fn unify(&mut self, expected: Ty, actual: Ty, span: Span) -> Result<(), Error> {
        self.attempt(|tx| tx.solve(expected, actual, span))
    }

    fn solve(&mut self, expected: Ty, actual: Ty, span: Span) -> Result<(), Error> {
        use Shape::*;
        push(&mut self.equations, (expected, actual))?;
        let before = self.trail.len();
        while let Some((a, b)) = self.equations.pop() {
            let (a, left) = self.find(a)?;
            let (b, right) = self.find(b)?;
            if a == b {
                continue;
            }
            match (left.shape, right.shape) {
                (Variable, _) | (_, Variable) | (Unit, Unit) | (I32, I32) | (Byte, Byte) => {}
                (Option(x), Option(y)) | (Pair(x), Pair(y)) => push(&mut self.equations, (x, y))?,
                (
                    Arrow {
                        argument: x,
                        latent: l,
                        result: r,
                    },
                    Arrow {
                        argument: y,
                        latent: m,
                        result: s,
                    },
                ) => {
                    if l != m {
                        push(
                            &mut self.graph.constraints,
                            RowEquality {
                                left: l,
                                right: m,
                                span: span.clone(),
                            },
                        )?;
                    }
                    push(&mut self.equations, (r, s))?;
                    push(&mut self.equations, (x, y))?;
                }
                (x, y) => {
                    return Err(Error::Mismatch {
                        expected: x.constructor(),
                        actual: y.constructor(),
                    })
                }
            }

            // Merge before visiting children. Each distinct merge removes
            // one root, even for a shared graph or a tentative cycle.
            let (root, winner, child, loser) = if left.rank >= right.rank {
                (a, left, b, right)
            } else {
                (b, right, a, left)
            };
            push(
                &mut self.trail,
                Undo {
                    child,
                    root,
                    rank: winner.rank,
                    shape: winner.shape,
                },
            )?;
            self.graph.nodes[child.index as usize].parent = root;
            let node = &mut self.graph.nodes[root.index as usize];
            node.rank += u8::from(winner.rank == loser.rank);
            if node.shape == Variable {
                node.shape = loser.shape;
            }
        }
        if self.trail.len() != before {
            self.check_finite(expected)?;
        }
        Ok(())
    }

    // After decomposition both sides have the same children modulo find.
    // Every changed class is reachable from the original equation. Any
    // newly created cycle must pass through one of these classes.
    fn check_finite(&mut self, root: Ty) -> Result<(), Error> {
        let active = self
            .graph
            .epoch
            .checked_add(2)
            .ok_or(Error::IdentityLimit)?;
        self.graph.epoch = active;
        push(&mut self.visits, (root, false))?;
        while let Some((id, leaving)) = self.visits.pop() {
            if leaving {
                self.step()?;
                self.graph.nodes[id.index as usize].visit = active + 1;
                continue;
            }
            let (id, node) = self.find(id)?;
            if node.visit == active {
                return Err(Error::InfiniteType);
            }
            if node.visit == active + 1 {
                continue;
            }
            self.graph.nodes[id.index as usize].visit = active;
            push(&mut self.visits, (id, true))?;
            match node.shape {
                Shape::Pair(t) | Shape::Option(t) => push(&mut self.visits, (t, false))?,
                Shape::Arrow {
                    argument, result, ..
                } => {
                    push(&mut self.visits, (result, false))?;
                    push(&mut self.visits, (argument, false))?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}
