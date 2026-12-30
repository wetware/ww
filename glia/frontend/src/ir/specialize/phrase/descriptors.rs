//! Translate block-local ground types to exact session identities. Each
//! submission stages a successor table. Only install it at begin_evaluation.
//! Dropping a rejected or cancelled preparation leaves the session untouched.
use super::{Budget, Failure, Limits, Plan, TypeId, TypeKey, TypeTable};
use crate::types::DeclarationId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Scalar(TypeKey),
    Option,
    List,
    Tuple,
    Nominal(DeclarationId),
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    shape: Shape,
    start: usize,
    len: usize,
}

/// Keep one registry per session. A descriptor is valid only in that session
/// and its committed successors. Never persist descriptors across restarts.
#[derive(Debug, Default)]
pub struct Registry {
    entries: Vec<Entry>,
    arguments: Vec<u64>,
}

/// Keep this map with its originating block. The descriptor identifies a
/// ground type. Constructor ordinals remain separate.
#[derive(Debug, Default)]
pub struct Translation(Vec<u64>);

impl Translation {
    pub fn descriptor(&self, local: TypeId) -> Option<u64> {
        self.0.get(local.index()).copied()
    }

    pub fn retained_bytes(&self) -> usize {
        self.0.capacity() * size_of::<u64>()
    }
}

#[derive(Debug)]
pub struct Prepared {
    /// Replace the session registry once evaluation begins, including when
    /// later execution fails after publishing some producer initializers.
    pub next: Registry,
    pub submission: Translation,
    /// Same order as Plan::producers().
    pub producers: Vec<Translation>,
    /// Cumulative allocation requests, including transient growth.
    pub requested_bytes: usize,
}

impl Prepared {
    pub fn retained_bytes(&self) -> usize {
        self.next.retained_bytes()
            + self.submission.retained_bytes()
            + self.producers.capacity() * size_of::<Translation>()
            + self
                .producers
                .iter()
                .map(Translation::retained_bytes)
                .sum::<usize>()
    }
}

impl Registry {
    pub fn retained_bytes(&self) -> usize {
        self.entries.capacity() * size_of::<Entry>() + self.arguments.capacity() * size_of::<u64>()
    }

    /// Pass the remaining admission allowance. The caller retains the old
    /// table during preparation and must include it in the live byte budget.
    pub fn prepare(
        &self,
        plan: &Plan,
        work: &mut u32,
        limits: Limits,
    ) -> Result<Prepared, Failure> {
        let mut budget = Budget::new(work, limits);
        let mut next = Self::default();
        for &entry in &self.entries {
            budget.push(&mut next.entries, entry)?;
        }
        for &arg in &self.arguments {
            budget.push(&mut next.arguments, arg)?;
        }
        let submission = next.translate(&plan.types, &mut budget)?;
        let mut producers = Vec::new();
        for producer in plan.producers() {
            let map = next.translate(&producer.body.types, &mut budget)?;
            budget.push(&mut producers, map)?;
        }
        Ok(Prepared {
            next,
            submission,
            producers,
            requested_bytes: budget.usage.requested,
        })
    }

    fn translate(
        &mut self,
        types: &TypeTable,
        budget: &mut Budget<'_>,
    ) -> Result<Translation, Failure> {
        let mut map = Translation::default();
        // Ground children precede their parents. Nominal applications link
        // only to type arguments, so recursive families require no unfolding.
        for &key in &types.keys {
            let start = self.arguments.len();
            let mut add = |id| {
                let child = map.descriptor(id).ok_or(Failure::InconsistentAnalysis)?;
                budget.push(&mut self.arguments, child)
            };
            let shape = match key {
                TypeKey::Option(id) => {
                    add(id)?;
                    Shape::Option
                }
                TypeKey::List(id) => {
                    add(id)?;
                    Shape::List
                }
                TypeKey::Pair(a, b) => {
                    add(a)?;
                    add(b)?;
                    Shape::Tuple
                }
                TypeKey::Tuple(seq) | TypeKey::Nominal(seq) => {
                    for &arg in types.sequence(seq) {
                        add(arg)?;
                    }
                    match key {
                        TypeKey::Tuple(_) => Shape::Tuple,
                        _ => Shape::Nominal(
                            types
                                .declaration(seq)
                                .ok_or(Failure::InconsistentAnalysis)?,
                        ),
                    }
                }
                TypeKey::Unit
                | TypeKey::I32
                | TypeKey::Bool
                | TypeKey::Byte
                | TypeKey::OptionByte
                | TypeKey::String
                | TypeKey::Bytes => Shape::Scalar(key),
            };
            let id = self.intern(shape, start, budget)?;
            budget.push(&mut map.0, id)?;
        }
        Ok(map)
    }

    fn intern(
        &mut self,
        shape: Shape,
        start: usize,
        budget: &mut Budget<'_>,
    ) -> Result<u64, Failure> {
        let args = &self.arguments[start..];
        for (index, entry) in self.entries.iter().enumerate() {
            budget.charge(1)?;
            if entry.shape == shape && entry.len == args.len() {
                budget.charge(args.len())?;
                if self.arguments[entry.start..entry.start + entry.len] == *args {
                    self.arguments.truncate(start);
                    return Ok(index as u64 + 1);
                }
            }
        }
        budget.push(
            &mut self.entries,
            Entry {
                shape,
                start,
                len: args.len(),
            },
        )?;
        Ok(self.entries.len() as u64)
    }
}
