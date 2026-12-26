//! Consumer-local source evidence for frontend analyses.
//!
//! `glia-library` owns canonical evidence, snapshot registration, non-module
//! source records, deterministic dense slots and the bounded `SourceRegistry`.
//! The frontend only consumes those contracts: it validates registered
//! declaration roles and exact per-source spans, and never embeds source bytes,
//! registry tokens or `SourceId` handles in observations.

pub use glia_library::{
    CanonicalError, Dependency, Digest, EvidenceOrigin, EvidenceRecord, Module, ModuleIdentity,
    NonModuleKind, NonModuleOrigin, NonModuleSource, ProjectionError, RegisteredSource,
    ResolvedGraph, Snapshot, SnapshotIdentity, SourceEvidence, SourceFile, SourceId,
    SourceRegistrationError, SourceRegistrationLimits, SourceRegistry, SourceSite, SourceTable,
    SourceTableError, SourceTableLimits,
};

use crate::Span;

/// Deterministic provenance summary for a registered source occurrence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceOrigin {
    Snapshot(EvidenceOrigin),
    NonModule(NonModuleOrigin),
}

pub(crate) fn span_in_bounds(text: &str, span: &Span) -> bool {
    span.start <= span.end
        && span.end <= text.len()
        && text.is_char_boundary(span.start)
        && text.is_char_boundary(span.end)
}

pub(crate) fn registered_text<'a>(source: RegisteredSource<'a>) -> Option<&'a str> {
    std::str::from_utf8(source.bytes()).ok()
}

/// Resolve an opaque legacy-compatible origin through a registered registry.
/// Unregistered slots, invalid spans and absent bytes return `None`.
pub fn resolve_source<'a>(
    registry: &'a SourceRegistry,
    origin: &crate::types::Origin,
) -> Option<RegisteredSource<'a>> {
    let source = registry.get_slot(origin.source)?;
    let text = registered_text(source)?;
    span_in_bounds(text, &origin.span).then_some(source)
}

/// Resolve a snapshot source origin to borrowed canonical evidence.
pub fn resolve_snapshot<'a>(
    registry: &'a SourceRegistry,
    origin: &crate::types::Origin,
) -> Option<SourceEvidence<'a>> {
    match resolve_source(registry, origin)? {
        RegisteredSource::Snapshot(record) => Some(record.as_evidence()),
        RegisteredSource::NonModule(_) => None,
    }
}

/// Deterministic provenance summary without source bytes or registry tokens.
pub fn resolve_origin(
    registry: &SourceRegistry,
    origin: &crate::types::Origin,
) -> Option<SourceOrigin> {
    match resolve_source(registry, origin)? {
        RegisteredSource::Snapshot(record) => Some(SourceOrigin::Snapshot(record.origin())),
        RegisteredSource::NonModule(source) => Some(SourceOrigin::NonModule(source.origin())),
    }
}

pub(crate) fn non_module(
    registry: &SourceRegistry,
    slot: u32,
    kind: NonModuleKind,
) -> Option<&NonModuleSource> {
    match registry.get_slot(slot)? {
        RegisteredSource::NonModule(source) if source.kind() == kind => Some(source),
        _ => None,
    }
}

pub(crate) fn snapshot_record_matches(record: &EvidenceRecord, expected: &EvidenceOrigin) -> bool {
    record.identity() == &expected.identity
        && record.module() == expected.module
        && record.path() == expected.path
        && record.digest() == expected.digest
}

pub(crate) fn snapshot_record_at<'a>(
    registry: &'a SourceRegistry,
    slot: u32,
    expected: &EvidenceOrigin,
) -> Option<&'a EvidenceRecord> {
    match registry.get_slot(slot)? {
        RegisteredSource::Snapshot(record) if snapshot_record_matches(record, expected) => {
            Some(record)
        }
        _ => None,
    }
}

pub(crate) fn copy_evidence_origin(
    origin: &EvidenceOrigin,
) -> Result<EvidenceOrigin, crate::types::Error> {
    let copy = |value: &str| {
        let mut out = String::new();
        out.try_reserve_exact(value.len())
            .map_err(|_| crate::types::Error::Allocation)?;
        out.push_str(value);
        Ok::<_, crate::types::Error>(out)
    };
    Ok(EvidenceOrigin {
        identity: SnapshotIdentity {
            root: copy(&origin.identity.root)?,
            descriptor: copy(&origin.identity.descriptor)?,
            inventory: copy(&origin.identity.inventory)?,
            profile: copy(&origin.identity.profile)?,
        },
        module: copy(&origin.module)?,
        path: copy(&origin.path)?,
        digest: origin.digest,
    })
}

pub(crate) fn copy_source_origin(
    origin: &SourceOrigin,
) -> Result<SourceOrigin, crate::types::Error> {
    let copy = |value: &str| {
        let mut out = String::new();
        out.try_reserve_exact(value.len())
            .map_err(|_| crate::types::Error::Allocation)?;
        out.push_str(value);
        Ok::<_, crate::types::Error>(out)
    };
    Ok(match origin {
        SourceOrigin::Snapshot(origin) => SourceOrigin::Snapshot(copy_evidence_origin(origin)?),
        SourceOrigin::NonModule(origin) => SourceOrigin::NonModule(NonModuleOrigin {
            kind: origin.kind,
            key: copy(&origin.key)?,
            digest: origin.digest,
            length: origin.length,
        }),
    })
}

pub(crate) fn source_origin_cost(origin: &SourceOrigin) -> usize {
    match origin {
        SourceOrigin::Snapshot(origin) => origin
            .identity
            .root
            .len()
            .saturating_add(origin.identity.descriptor.len())
            .saturating_add(origin.identity.inventory.len())
            .saturating_add(origin.identity.profile.len())
            .saturating_add(origin.module.len())
            .saturating_add(origin.path.len()),
        SourceOrigin::NonModule(origin) => origin.key.len(),
    }
}
