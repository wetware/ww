//! Consumer-local source evidence for frontend analyses.
//!
//! The canonical evidence schema, digest specification, snapshot projection
//! and bounded `SourceTable` are owned by `glia-library`. The frontend only
//! consumes those contracts: it validates registered declaration origins,
//! resolves exact per-source spans through the table, and never embeds source
//! bytes, table tokens or `SourceId` handles in observations.

pub use glia_library::{
    CanonicalError, Dependency, Digest, EvidenceOrigin, EvidenceRecord, Module, ModuleIdentity,
    ProjectionError, ResolvedGraph, Snapshot, SnapshotIdentity, SourceEvidence, SourceFile,
    SourceId, SourceSite, SourceTable, SourceTableError, SourceTableLimits,
};

use crate::Span;
use sha2::{Digest as _, Sha256};

/// Build one validated canonical evidence record for non-module frontend
/// source text (command, operation prelude or scheme declarations).
///
/// The caller supplies the exact snapshot identity, module name and signed
/// path coordinates. Validation, digest verification and canonical framing
/// remain in `glia-library`.
pub fn evidence_record(
    identity: &SnapshotIdentity,
    module: &str,
    path: &str,
    source: &str,
) -> Result<EvidenceRecord, CanonicalError> {
    let bytes = source.as_bytes();
    let digest = Digest::sha256(Sha256::digest(bytes).into());
    let evidence = SourceEvidence {
        identity,
        module,
        path,
        digest,
        bytes,
    };
    EvidenceRecord::from_evidence(&evidence)
}

pub(crate) fn evidence_text<'a>(evidence: &SourceEvidence<'a>) -> Option<&'a str> {
    std::str::from_utf8(evidence.bytes).ok()
}

pub(crate) fn span_in_bounds(text: &str, span: &Span) -> bool {
    span.start <= span.end
        && span.end <= text.len()
        && text.is_char_boundary(span.start)
        && text.is_char_boundary(span.end)
}

/// Resolve an opaque legacy-compatible origin through a registered table.
/// Unregistered slots and malformed spans return `None`.
pub fn resolve_origin<'a>(
    table: &'a SourceTable,
    origin: &crate::types::Origin,
) -> Option<SourceEvidence<'a>> {
    let evidence = table.get_slot(origin.source)?;
    let text = evidence_text(&evidence)?;
    span_in_bounds(text, &origin.span).then_some(evidence)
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
