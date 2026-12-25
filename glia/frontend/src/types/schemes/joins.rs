//! Construction-time effect accumulation. Logical joins belong to the
//! declaration. Instantiation substitutes physical slots without copying events.
use super::{
    push, BindingId, Error, Graph, InstanceId, Origin, Row, Shape, Transaction, MAX_NODES,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Identity {
    EmptyLeft,
    EmptyRight,
    Identical,
}

/// A position in the construction history, independent of solver identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinSource {
    Row,
    Join { index: u32, birth: u32 },
    Call(InstanceId),
}

/// Keep the operand for further joins. Project to a row for a judgment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JoinOperand {
    row: Row,
    source: JoinSource,
}

impl From<Row> for JoinOperand {
    fn from(row: Row) -> Self {
        Self {
            row,
            source: JoinSource::Row,
        }
    }
}

impl JoinOperand {
    pub fn row(self) -> Row {
        self.row
    }

    pub fn source(self) -> JoinSource {
        self.source
    }

    // A discarded join or call may still point to a live shared constant.
    // Validate the occurrence as well as its physical row.
    fn checked(self, graph: &Graph) -> Result<Row, Error> {
        match self.source {
            JoinSource::Row => {}
            JoinSource::Call(id) => {
                graph.checked_use(id)?;
            }
            JoinSource::Join { index, .. } => {
                if graph
                    .schemes
                    .joins
                    .get(index as usize)
                    .is_none_or(|j| j.result != self)
                {
                    return Err(Error::InvalidHandle);
                }
            }
        }
        Ok(self.row)
    }
}

/// One source construction. None means the binary row was retained.
#[derive(Debug)]
pub struct Join {
    pub left: JoinOperand,
    pub right: JoinOperand,
    pub result: JoinOperand,
    pub origin: Origin,
    pub identity: Option<Identity>,
    pub(super) uses: u32,
    pub(super) equations: u32,
}

impl Graph {
    /// The checked RHS, including weak declarations. Alias lookups have
    /// no joins of their own. Follow `initializer` for their target.
    pub fn initializer_joins(&self, id: BindingId) -> Result<&[Join], Error> {
        let range = &self.schemes.binding(id)?.joins;
        Ok(&self.joins()[range.start as usize..range.end as usize])
    }

    /// Direct constructions only. Follow nested uses through correspondence.
    pub fn joins(&self) -> &[Join] {
        &self.schemes.joins
    }

    #[cfg(test)]
    pub(crate) fn join_mut(&mut self, index: usize) -> Option<&mut Join> {
        self.schemes.joins.get_mut(index)
    }
}

impl Transaction<'_> {
    /// Read-only access to joins already constructed in this transaction.
    pub(crate) fn joins(&self) -> &[Join] {
        &self.graph.schemes.joins
    }

    /// True only for a proved fixed-empty row in the current graph.
    pub(crate) fn row_is_empty(&self, row: Row) -> bool {
        self.graph.row_is_empty(row)
    }

    /// Identify the first arrow's latent effect at this particular use.
    pub fn call_effect(&mut self, id: InstanceId) -> Result<JoinOperand, Error> {
        self.call_operand(id, None)
    }

    /// Only a variable that lost its merge lacks a stored arrow at a
    /// checked call site. Use the resolved latent row for that case alone.
    pub(crate) fn call_operand(
        &mut self,
        id: InstanceId,
        refined: Option<Row>,
    ) -> Result<JoinOperand, Error> {
        self.attempt(|tx| {
            tx.step()?;
            let ty = tx.graph.checked_use(id)?.instance.ty;
            // The instance's arrow can lose a later union by rank. Retain
            // the original latent handle, even after an exact equality.
            match tx.node(ty)?.shape {
                Shape::Arrow { latent, .. } => Ok(JoinOperand {
                    row: latent,
                    source: JoinSource::Call(id),
                }),
                Shape::Variable => refined.map(JoinOperand::from).ok_or(Error::InvalidHandle),
                _ => Err(Error::InvalidHandle),
            }
        })
    }

    /// Combine already checked effects. This never evaluates either operand.
    /// Use `join_constraint` when the caller needs a distinct constraint endpoint or
    /// the exact propagation path through an inspectable binary expression.
    pub fn join(
        &mut self,
        left: impl Into<JoinOperand>,
        right: impl Into<JoinOperand>,
        origin: impl Into<Origin>,
    ) -> Result<JoinOperand, Error> {
        self.record_join(left.into(), right.into(), origin.into(), true)
    }

    /// Keep a distinct binary endpoint for a pin, an explicit equation or
    /// any proof-sensitive path. Preserve the same ordered occurrence links.
    pub fn join_constraint(
        &mut self,
        left: impl Into<JoinOperand>,
        right: impl Into<JoinOperand>,
        origin: impl Into<Origin>,
    ) -> Result<JoinOperand, Error> {
        self.record_join(left.into(), right.into(), origin.into(), false)
    }

    fn record_join(
        &mut self,
        left: JoinOperand,
        right: JoinOperand,
        origin: Origin,
        simplify: bool,
    ) -> Result<JoinOperand, Error> {
        self.attempt(|tx| {
            tx.step()?;
            let a = left.checked(tx.graph)?;
            let b = right.checked(tx.graph)?;
            let x = tx.row(a)?;
            let y = tx.row(b)?;
            let index = tx.graph.schemes.joins.len();
            if index == MAX_NODES {
                return Err(Error::SchemeLimit);
            }
            let (row, identity) = if simplify && x.constant() == Some(0) {
                (b, Some(Identity::EmptyLeft))
            } else if simplify && y.constant() == Some(0) {
                (a, Some(Identity::EmptyRight))
            } else if simplify && a == b {
                (a, Some(Identity::Identical))
            } else {
                (tx.union(a, b, origin.clone())?, None)
            };
            let result = JoinOperand {
                row,
                source: JoinSource::Join {
                    index: index as u32,
                    birth: tx.birth,
                },
            };
            let store = &mut tx.graph.schemes;
            push(
                &mut store.joins,
                Join {
                    left,
                    right,
                    result,
                    origin,
                    identity,
                    uses: store.uses.len() as u32,
                    equations: tx.graph.constraints.len() as u32,
                },
            )?;
            match identity {
                Some(Identity::EmptyLeft) => tx.stats.empty_left += 1,
                Some(Identity::EmptyRight) => tx.stats.empty_right += 1,
                Some(Identity::Identical) => tx.stats.identical += 1,
                None => {}
            }
            Ok(result)
        })
    }
}
