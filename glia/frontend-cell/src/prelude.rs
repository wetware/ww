//! Fixed declaration sites in this compiler image. Selection supplies checker
//! facts only. Neither command input nor runtime grants select declarations.
use glia_frontend::{
    analysis::{
        analyze_with_ordinary, Analysis, Failure, OperationDeclaration, OperationKind,
        OrdinaryDeclaration, OrdinaryKind, Prelude, RangeOp, Retention,
    },
    types::{Origin, Planning},
};

#[path = "../../byte_prelude.rs"]
mod sites;
use sites::ORDINARY_REVISION;

#[allow(dead_code)]
pub(super) const ORDINARY_SOURCE: &str = sites::ORDINARY_SOURCE;
#[allow(dead_code)]
pub(super) const OPERATIONS: Prelude<'static> = sites::OPERATIONS;
#[allow(dead_code)]
pub(super) fn ordinary_declarations(source: u32) -> [OrdinaryDeclaration; sites::SITE_COUNT] {
    sites::declarations_at(source)
}

#[allow(dead_code)]
pub(super) fn operation_declarations(source: u32) -> [OperationDeclaration; 3] {
    sites::operation_declarations_at(source)
}

#[allow(
    clippy::result_large_err,
    reason = "Forward the checker failure without allocating on resource exhaustion"
)]
pub(super) fn analyze<'s>(
    source: &'s str,
    revision: u32,
    work: &mut u32,
    planning: Planning,
) -> Result<Analysis<'s>, Failure> {
    if [
        sites::BYTE_OPERATIONS.revision,
        OPERATIONS.revision,
        ORDINARY_REVISION,
        sites::RANGE_REVISION,
    ]
    .contains(&revision)
    {
        return Err(Failure::InvalidHandle);
    }
    analyze_with_ordinary(
        source,
        revision,
        Some(OPERATIONS),
        &sites::declarations(),
        work,
        planning,
        Retention::Conservative,
    )
}
