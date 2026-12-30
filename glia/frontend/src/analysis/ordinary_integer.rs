//! Closed integer declarations. A caller must supply a declaration identity.
use crate::numeric::IntegerKind;
use crate::types::{Error, Row, Shape, Transaction, Ty};

/// Integer conversion declarations in the closed numeric family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntegerFunction {
    /// Lossless conversion from the source kind.
    From(IntegerKind),
    /// Explicit low-bits wrapping conversion from the source kind.
    WrappingFrom(IntegerKind),
}

impl IntegerFunction {
    pub(super) fn name(self, kind: IntegerKind) -> (&'static str, &'static str) {
        use IntegerKind::*;
        let module = match kind {
            U8 => "U8",
            I32 => "I32",
            U32 => "U32",
            I64 => "I64",
            U64 => "U64",
        };
        let member = match self {
            Self::From(U8) => "from_u8",
            Self::From(I32) => "from_i32",
            Self::From(U32) => "from_u32",
            Self::From(I64) => "from_i64",
            Self::From(U64) => "from_u64",
            Self::WrappingFrom(U8) => "wrapping_from_u8",
            Self::WrappingFrom(I32) => "wrapping_from_i32",
            Self::WrappingFrom(U32) => "wrapping_from_u32",
            Self::WrappingFrom(I64) => "wrapping_from_i64",
            Self::WrappingFrom(U64) => "wrapping_from_u64",
        };
        (module, member)
    }

    fn lossless(source: IntegerKind, target: IntegerKind) -> bool {
        source != target
            && source.min_value().convert(target).is_some()
            && source.max_value().convert(target).is_some()
    }

    pub(super) fn signature(
        self,
        kind: IntegerKind,
        tx: &mut Transaction<'_>,
        empty: Row,
    ) -> Result<Ty, Error> {
        let source = match self {
            Self::From(source) if Self::lossless(source, kind) => source,
            Self::WrappingFrom(source) if source != kind => source,
            _ => return Err(Error::InvalidHandle),
        };
        let output = tx.alloc(Shape::Integer(kind))?;
        let input = tx.alloc(Shape::Integer(source))?;
        tx.alloc(Shape::Arrow {
            argument: input,
            latent: empty,
            result: output,
        })
    }
}
