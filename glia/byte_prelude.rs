//! Image-local sites shared by command checking and checked IR admission.
use super::{OrdinaryDeclaration, OrdinaryKind, Origin, Prelude};

pub(super) const OPERATIONS: Prelude<'static> = Prelude {
    revision: 2,
    source: "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}
operation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}",
};

// Revision 3 contains one ordinary declaration name per line. The checker
// supplies the scheme for each kind and issues fresh IDs for each analysis.
pub(super) const ORDINARY_REVISION: u32 = 3;
const SITES: [(&str, OrdinaryKind); 3] = [
    ("Byte::of_i32", OrdinaryKind::ByteOfI32),
    ("Byte::to_i32", OrdinaryKind::ByteToI32),
    ("Option::fold", OrdinaryKind::OptionFold),
];

pub(super) fn declarations() -> [OrdinaryDeclaration; 3] {
    let mut start = 0;
    SITES.map(|(name, kind)| {
        let span = start..start + name.len();
        start = span.end + 1;
        OrdinaryDeclaration {
            kind,
            origin: Origin {
                source: ORDINARY_REVISION,
                span,
            },
        }
    })
}
