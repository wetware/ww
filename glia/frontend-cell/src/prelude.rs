//! Fixed declaration sites in this compiler image. Selection supplies checker
//! facts only. Neither command input nor runtime grants select declarations.
use glia_frontend::{
    analysis::{
        analyze_with_ordinary, Analysis, Failure, OrdinaryDeclaration, OrdinaryKind, Prelude,
        Retention,
    },
    types::{Origin, Planning},
};

#[path = "../../byte_prelude.rs"]
mod sites;
use sites::ORDINARY_REVISION;

#[allow(dead_code)]
pub(super) const ORDINARY_SOURCE: &str = "Byte::of_i32\nByte::to_i32\nOption::fold";
pub(super) const OPERATIONS: Prelude<'static> = sites::OPERATIONS;

#[allow(dead_code)]
pub(super) fn ordinary_declarations(source: u32) -> [OrdinaryDeclaration; 3] {
    let mut start = 0;
    [
        ("Byte::of_i32", OrdinaryKind::ByteOfI32),
        ("Byte::to_i32", OrdinaryKind::ByteToI32),
        ("Option::fold", OrdinaryKind::OptionFold),
    ]
    .map(|(name, kind)| {
        let span = start..start + name.len();
        start = span.end + 1;
        OrdinaryDeclaration {
            kind,
            origin: Origin { source, span },
        }
    })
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
