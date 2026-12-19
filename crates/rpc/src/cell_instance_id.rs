//! An opaque name for one Cell execution. It carries no capability or liveness.

use crate::system_capnp::executor;
use rand::{rngs::OsRng, TryRngCore};
use std::{fmt, str::FromStr};

const PREFIX: &str = "ww:cell:v1:";

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CellInstanceId([u8; 32]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidCellInstanceId;

impl fmt::Display for InvalidCellInstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid Wetware Cell instance ID")
    }
}

impl std::error::Error for InvalidCellInstanceId {}

impl CellInstanceId {
    /// Sample a fresh ID for each execution, including after a Host restart.
    pub fn generate() -> capnp::Result<Self> {
        let mut bytes = [0; 32];
        OsRng.try_fill_bytes(&mut bytes).map_err(|error| {
            capnp::Error::failed(format!("Cell instance ID generation failed: {error}"))
        })?;
        Ok(Self(bytes))
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, InvalidCellInstanceId> {
        bytes
            .try_into()
            .map(Self)
            .map_err(|_| InvalidCellInstanceId)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Copy the ID out of the reply. Only an absent field means a legacy reply.
    pub fn from_spawn_result(
        result: executor::spawn_results::Reader<'_>,
    ) -> capnp::Result<Option<Self>> {
        if !result.has_instance_id() {
            return Ok(None);
        }
        Self::from_bytes(result.get_instance_id()?.get_bytes()?)
            .map(Some)
            .map_err(|error| capnp::Error::failed(error.to_string()))
    }
}

impl fmt::Display for CellInstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{PREFIX}{}", hex::encode(self.0))
    }
}

impl FromStr for CellInstanceId {
    type Err = InvalidCellInstanceId;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let hex = value.strip_prefix(PREFIX).ok_or(InvalidCellInstanceId)?;
        if hex.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err(InvalidCellInstanceId);
        }
        let mut bytes = [0; 32];
        hex::decode_to_slice(hex, &mut bytes).map_err(|_| InvalidCellInstanceId)?;
        Ok(Self(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_cell_instance_id() {
        let id = CellInstanceId::from_bytes(&[0xab; 32]).unwrap();
        let text = format!("ww:cell:v1:{}", "ab".repeat(32));
        assert_eq!(id.to_string(), text);
        assert_eq!(text.parse(), Ok(id));
        for invalid in [
            text.replace("v1", "v2"),
            text.replace("ab", "AB"),
            text.replace("ab", "gg"),
            text[1..].to_owned(),
            text[..text.len() - 2].to_owned(),
            format!("{text}00"),
        ] {
            assert_eq!(
                invalid.parse::<CellInstanceId>(),
                Err(InvalidCellInstanceId)
            );
        }
    }
}
