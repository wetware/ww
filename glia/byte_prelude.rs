//! Image-local sites shared by command checking and checked IR admission.
use super::RangeOp;
use super::{
    OperationDeclaration, OperationKind, OrdinaryDeclaration, OrdinaryKind, Origin, Prelude,
};

// Keep the first-command inventory independently identifiable. Revision 4
// adds one operation, without changing either byte signature or its span.
macro_rules! byte_operations {
    () => {
        "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}
operation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}"
    };
}

const BYTE_CONTRACTS: [OperationDeclaration; 2] = [
    OperationDeclaration {
        kind: OperationKind::ReadByte,
        origin: Origin {
            source: 2,
            span: 10..23,
        },
    },
    OperationDeclaration {
        kind: OperationKind::WriteByte,
        origin: Origin {
            source: 2,
            span: 89..103,
        },
    },
];

const OPERATION_CONTRACTS: [OperationDeclaration; 3] = [
    OperationDeclaration {
        kind: OperationKind::ReadByte,
        origin: Origin {
            source: 4,
            span: 10..23,
        },
    },
    OperationDeclaration {
        kind: OperationKind::WriteByte,
        origin: Origin {
            source: 4,
            span: 89..103,
        },
    },
    OperationDeclaration {
        kind: OperationKind::WriteString,
        origin: Origin {
            source: 4,
            span: 164..180,
        },
    },
];

pub(super) const BYTE_OPERATIONS: Prelude<'static> = Prelude {
    revision: 2,
    source: byte_operations!(),
    contracts: &BYTE_CONTRACTS,
};

pub(super) const OPERATIONS: Prelude<'static> = Prelude {
    revision: 4,
    source: concat!(
        byte_operations!(),
        "\noperation IO::write_string : string -> unit !{output,suspend,fail(WriteError)}"
    ),
    contracts: &OPERATION_CONTRACTS,
};

// Revision 3 contains one ordinary declaration name per line. The checker
// supplies the scheme for each kind and issues fresh IDs for each analysis.
pub(super) const ORDINARY_REVISION: u32 = 3;
// Revision 5 extends the original prefix. FHS tables assign their own slot.
pub(super) const RANGE_REVISION: u32 = 5;
pub(super) const ORDINARY_SOURCE: &str = "Byte::of_i32\nByte::to_i32\nOption::fold\nString::bytes\nString::len\nBytes::len\nString::get\nBytes::get\nBytes::is_utf8\nString::rune_count";
pub(crate) const SITE_COUNT: usize = 10;
const SITES: [(&str, OrdinaryKind); SITE_COUNT] = [
    ("Byte::of_i32", OrdinaryKind::ByteOfI32),
    ("Byte::to_i32", OrdinaryKind::ByteToI32),
    ("Option::fold", OrdinaryKind::OptionFold),
    ("String::bytes", OrdinaryKind::Range(RangeOp::StringBytes)),
    ("String::len", OrdinaryKind::Range(RangeOp::StringLen)),
    ("Bytes::len", OrdinaryKind::Range(RangeOp::BytesLen)),
    ("String::get", OrdinaryKind::Range(RangeOp::StringGet)),
    ("Bytes::get", OrdinaryKind::Range(RangeOp::BytesGet)),
    ("Bytes::is_utf8", OrdinaryKind::Range(RangeOp::IsUtf8)),
    (
        "String::rune_count",
        OrdinaryKind::Range(RangeOp::RuneCount),
    ),
];

pub(super) fn operation_declarations_at(source: u32) -> [OperationDeclaration; 3] {
    [
        ("IO::read_byte", OperationKind::ReadByte),
        ("IO::write_byte", OperationKind::WriteByte),
        ("IO::write_string", OperationKind::WriteString),
    ]
    .map(|(name, kind)| {
        let start = OPERATIONS
            .source
            .find(name)
            .expect("operation source lists every site");
        OperationDeclaration {
            kind,
            origin: Origin {
                source,
                span: start..start + name.len(),
            },
        }
    })
}

pub(super) fn declarations_at(source: u32) -> [OrdinaryDeclaration; SITE_COUNT] {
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

pub(super) fn declarations() -> [OrdinaryDeclaration; SITE_COUNT] {
    let mut entries = declarations_at(RANGE_REVISION);
    // Preserve the original three image-local declaration identities.
    for entry in &mut entries[..3] {
        entry.origin.source = ORDINARY_REVISION;
    }
    entries
}
