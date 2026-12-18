//! Portable user identity. Neither a login credential nor proof of authority.

use cid::multihash::Multihash;
use ed25519_dalek::VerifyingKey;
use libp2p_identity::{ed25519, PublicKey};

const DOMAIN: &[u8] = b"ww:user:v1\0";
const IDENTITY: u64 = 0;

/// A user's identity public key, independent of Host, policy and epoch.
///
/// The v1 wire value (Cap'n Proto `Data`) is an identity multihash of
/// `ww:user:v1\0` followed by the canonical libp2p Ed25519 PublicKey protobuf.
/// In hex this is `002f77773a757365723a76310008011220` followed by the
/// 32 compressed public key bytes. Accept only canonical encodings of
/// nonidentity points in the prime-order subgroup. Decoding must reproduce
/// the exact 49 input bytes. The ID embeds the public key in cleartext.
/// Only trusted policy can associate a verified login credential with a user.
/// Rotating a login credential preserves this ID. Replacing the identity
/// key creates a different ID.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct UserId(Multihash<64>);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidUserId;

impl std::fmt::Display for InvalidUserId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid Wetware user identity")
    }
}

impl std::error::Error for InvalidUserId {}

// Dalek accepts some noncanonical encodings. Require one encoding per
// nonidentity point in the Ed25519 prime-order subgroup.
pub(crate) fn valid_key(key: &VerifyingKey) -> bool {
    let point = key.to_edwards();
    !key.is_weak() && point.compress().to_bytes() == key.to_bytes() && point.is_torsion_free()
}

impl UserId {
    /// Derive the ID from the identity key, even when a different key signs logins.
    pub fn from_public_key(key: &VerifyingKey) -> Result<Self, InvalidUserId> {
        if !valid_key(key) {
            return Err(InvalidUserId);
        }
        let public =
            ed25519::PublicKey::try_from_bytes(key.as_bytes()).map_err(|_| InvalidUserId)?;
        let protobuf = PublicKey::from(public).encode_protobuf();
        let digest = [DOMAIN, &protobuf].concat();
        Multihash::wrap(IDENTITY, &digest)
            .map(Self)
            .map_err(|_| InvalidUserId)
    }

    pub fn to_bytes(self) -> Vec<u8> {
        self.0.to_bytes()
    }

    /// Reject alternate multihashes, protobuf encodings and key representations.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, InvalidUserId> {
        if bytes.len() != 49 {
            return Err(InvalidUserId);
        }
        let hash = Multihash::<64>::from_bytes(bytes).map_err(|_| InvalidUserId)?;
        let protobuf = hash.digest().strip_prefix(DOMAIN).ok_or(InvalidUserId)?;
        let key = PublicKey::try_decode_protobuf(protobuf)
            .map_err(|_| InvalidUserId)?
            .try_into_ed25519()
            .map_err(|_| InvalidUserId)?;
        let key = VerifyingKey::from_bytes(&key.to_bytes()).map_err(|_| InvalidUserId)?;
        let id = Self::from_public_key(&key)?;
        (id.to_bytes() == bytes).then_some(id).ok_or(InvalidUserId)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 8032 section 7.1, test vectors 1 and 2.
    const KEYS: [&str; 2] = [
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
    ];

    // Complete wire vectors, independent of the encoder and its constants.
    const WIRE: [&str; 2] = [
        "002f77773a757365723a76310008011220d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        "002f77773a757365723a763100080112203d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
    ];

    #[test]
    fn canonical_identity_vectors() {
        let ids = [0, 1].map(|i| {
            let hex_key = KEYS[i];
            let bytes = hex::decode(hex_key).unwrap().try_into().unwrap();
            let key = VerifyingKey::from_bytes(&bytes).unwrap();
            let id = UserId::from_public_key(&key).unwrap();
            let wire = hex::decode(WIRE[i]).unwrap();
            assert_eq!(id.to_bytes(), wire);
            assert_eq!(UserId::from_bytes(&wire), Ok(id));
            let public = PublicKey::from(ed25519::PublicKey::try_from_bytes(&bytes).unwrap());
            assert!(UserId::from_bytes(&public.to_peer_id().to_bytes()).is_err());
            assert!(libp2p_identity::PeerId::from_bytes(&wire).is_err());
            id
        });
        assert_ne!(ids[0], ids[1]);
    }

    #[test]
    fn reject_invalid_or_noncanonical_ids() {
        let mut wire = hex::decode(WIRE[0]).unwrap();
        assert!(UserId::from_bytes(&wire[1..]).is_err());
        let mut trailing = wire.clone();
        trailing.push(0);
        assert!(UserId::from_bytes(&trailing).is_err());
        for index in [0, 1, 2, 11, 14, 16] {
            wire[index] ^= 1;
            assert!(UserId::from_bytes(&wire).is_err());
            wire[index] ^= 1;
        }
        // Reorder equivalent protobuf fields.
        let mut reordered = wire.clone();
        reordered[13..].rotate_left(2);
        assert!(UserId::from_bytes(&reordered).is_err());
        for invalid in [[0; 32], [0xff; 32], [2; 32]] {
            wire[17..].copy_from_slice(&invalid);
            assert!(UserId::from_bytes(&wire).is_err());
        }
    }
}
