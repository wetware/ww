//! Fixed declaration sites in this compiler image. Selection supplies checker
//! facts only. Neither command input nor runtime grants select declarations.
use glia_frontend::{
    analysis::{
        analyze_with_ordinary, Analysis, Failure, OrdinaryDeclaration, OrdinaryKind, Prelude,
        Retention,
    },
    types::{Origin, Planning},
};

const OPERATIONS: Prelude<'static> = Prelude {
    revision: 2,
    source: "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}
operation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}",
};

// Revision 3 contains one ordinary declaration name per line. The checker
// supplies the scheme for each kind and issues fresh IDs for each analysis.
const ORDINARY_REVISION: u32 = 3;
const SITES: [(&str, OrdinaryKind); 3] = [
    ("Byte::of_i32", OrdinaryKind::ByteOfI32),
    ("Byte::to_i32", OrdinaryKind::ByteToI32),
    ("Option::fold", OrdinaryKind::OptionFold),
];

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
    if revision == OPERATIONS.revision || revision == ORDINARY_REVISION {
        return Err(Failure::InvalidHandle);
    }
    let mut start = 0;
    let ordinary = SITES.map(|(name, kind)| {
        let span = start..start + name.len();
        start = span.end + 1;
        OrdinaryDeclaration {
            kind,
            origin: Origin {
                source: ORDINARY_REVISION,
                span,
            },
        }
    });
    analyze_with_ordinary(
        source,
        revision,
        Some(OPERATIONS),
        &ordinary,
        work,
        planning,
        Retention::Conservative,
    )
}
