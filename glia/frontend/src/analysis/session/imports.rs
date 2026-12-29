//! Immutable input to module checking, retained separately from runtime plans.
//! A resolved graph contains each name once, in dependency order. Only
//! committed generations can match a subsequent resolution.
use super::super::{modules::ModuleInterface, Failure};
use crate::lookup::MODULE_LIMITS;
use crate::source::{ModuleGeneration, ModuleIdentity, SourceTable};
use crate::types::{self, Error};
use std::sync::Arc;

struct Entry {
    module: ModuleIdentity,
    text: Arc<str>,
    dependencies: Vec<ModuleGeneration>,
}

#[derive(Default)]
pub(super) struct Batch {
    entries: Vec<Entry>,
    bytes: usize,
}

pub(super) struct Sources {
    committed: Batch,
    next: ModuleGeneration,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            committed: Batch::default(),
            next: ModuleGeneration {
                owner: SourceTable::fresh_owner(),
                slot: 0,
            },
        }
    }
}

impl Sources {
    pub(super) fn select(
        &mut self,
        pending: &mut Batch,
        sources: &SourceTable,
        module: &mut ModuleIdentity,
        imports: &[ModuleInterface<'_>],
        work: &mut u32,
    ) -> Result<(), Failure> {
        let text = sources
            .text_arc(module.slot())
            .ok_or(Failure::InvalidHandle)?;
        let bytes = module
            .name()
            .len()
            .saturating_add(module.path().len())
            .saturating_add(text.len());
        let dependencies = || imports.iter().map(|i| i.module().generation());
        for old in &self.committed.entries {
            types::charge(work, 1).map_err(Failure::Resource)?;
            if old.text.len() != text.len() || old.dependencies.len() != imports.len() {
                continue;
            }
            types::charge(work, bytes.saturating_add(imports.len())).map_err(Failure::Resource)?;
            if old.module.name() == module.name()
                && old.module.path() == module.path()
                && old.text == text
                && old.dependencies.iter().copied().eq(dependencies())
            {
                module.generation = old.module.generation();
                return Ok(());
            }
        }

        // Separate lifetime allowance. The entry limit also bounds edges:
        // each dependency is distinct and precedes its user.
        let limit = Failure::Resource(Error::SchemeLimit);
        if self.committed.entries.len() + pending.entries.len() >= MODULE_LIMITS.max_entries
            || bytes > MODULE_LIMITS.max_total_source_bytes - self.committed.bytes - pending.bytes
        {
            return Err(limit);
        }
        types::charge(work, 1 + imports.len()).map_err(Failure::Resource)?;
        let mut edges = Vec::new();
        edges
            .try_reserve_exact(imports.len())
            .map_err(|_| Failure::Resource(Error::Allocation))?;
        edges.extend(dependencies());
        // A rejected admission can have observed this ID. Never issue it again.
        module.generation = self.next;
        self.next.slot = self.next.slot.checked_add(1).ok_or(limit)?;
        types::push(
            &mut pending.entries,
            Entry {
                module: module.clone(),
                text,
                dependencies: edges,
            },
        )
        .map_err(Failure::Resource)?;
        pending.bytes += bytes;
        Ok(())
    }

    pub(super) fn reserve(&mut self, pending: &Batch) -> Result<(), Failure> {
        self.committed
            .entries
            .try_reserve(pending.entries.len())
            .map_err(|_| Failure::Resource(Error::Allocation))
    }

    pub(super) fn commit(&mut self, pending: Batch) {
        self.committed.entries.extend(pending.entries);
        self.committed.bytes += pending.bytes;
    }
}
