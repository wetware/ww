//! Image-local sites shared by command checking and checked IR admission.
use super::{OrdinaryDeclaration, OrdinaryKind, Origin, Prelude};

// Keep the first-command inventory independently identifiable. Revision 4
// adds one operation, without changing either byte signature or its span.
macro_rules! byte_operations {
    () => {
        "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}
operation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}"
    };
}

pub(super) const BYTE_OPERATIONS: Prelude<'static> = Prelude {
    revision: 2,
    source: byte_operations!(),
};

pub(super) const OPERATIONS: Prelude<'static> = Prelude {
    revision: 4,
    source: concat!(
        byte_operations!(),
        "\noperation IO::write_string : string -> unit !{output,suspend,fail(WriteError)}"
    ),
};

// Revision 3 contains one ordinary declaration name per line. The checker
// supplies the scheme for each kind and issues fresh IDs for each analysis.
pub(super) const ORDINARY_REVISION: u32 = 3;
pub(super) const ORDINARY_SOURCE: &str = "Byte::of_i32\nByte::to_i32\nOption::fold";
const SITES: [(&str, OrdinaryKind); 3] = [
    ("Byte::of_i32", OrdinaryKind::ByteOfI32),
    ("Byte::to_i32", OrdinaryKind::ByteToI32),
    ("Option::fold", OrdinaryKind::OptionFold),
];

pub(super) fn declarations_at(source: u32) -> [OrdinaryDeclaration; 3] {
    SITES.map(|(name, kind)| {
        let start = ORDINARY_SOURCE
            .find(name)
            .expect("ordinary declaration source lists every site");
        OrdinaryDeclaration {
            kind,
            origin: Origin {
                source,
                span: start..start + name.len(),
            },
        }
    })
}

pub(super) fn declarations() -> [OrdinaryDeclaration; 3] {
    declarations_at(ORDINARY_REVISION)
}
