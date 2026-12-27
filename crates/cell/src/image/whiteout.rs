//! Canonical encoding for an explicit, root-only Composer whiteout layer.

use anyhow::{ensure, Result};
use cid::Cid;
use serde::de::{Error, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use super::{codec, CompositionError, GuestTarget};

pub const WHITEOUT_PROFILE: &str = "wetware-composer-whiteout-v1";
pub(super) const CODEC: u64 = 0x71;
pub(super) const MAX_BYTES: usize = 64 * 1024;
pub(super) const MAX_PATHS: usize = 128;

#[derive(Deserialize, Serialize)]
struct Manifest<'a>(
    #[serde(borrow)] &'a str,
    Option<Cid>,
    #[serde(borrow, deserialize_with = "bounded_paths")] Vec<&'a str>,
);

/// Encode one whiteout layer. Paths can arrive in any order. The payload, when
/// present, must identify an ordinary UnixFS directory verified by Composer.
pub fn encode_whiteout_layer(payload: Option<Cid>, paths: &[&str]) -> Result<(Cid, Vec<u8>)> {
    ensure!(
        paths.len() <= MAX_PATHS,
        CompositionError::ResourceLimit("whiteout path count exceeds 128")
    );
    check_size(
        paths
            .iter()
            .fold(0usize, |total, path| total.saturating_add(path.len())),
    )?;
    let mut paths = paths.to_vec();
    paths.sort_unstable();
    validate(payload, &paths)?;
    let bytes = serde_ipld_dagcbor::to_vec(&Manifest(WHITEOUT_PROFILE, payload, paths))?;
    check_size(bytes.len())?;
    let hash = cid::multihash::Multihash::wrap(0x12, &Sha256::digest(&bytes))?;
    Ok((Cid::new_v1(CODEC, hash), bytes))
}

pub(super) fn decode(cid: &Cid, bytes: &[u8]) -> Result<(Option<Cid>, Vec<GuestTarget>)> {
    check_size(bytes.len())?;
    ensure!(
        cid.codec() == CODEC && cid.version() == cid::Version::V1,
        CompositionError::UnsupportedProfile("expected a CIDv1 DAG-CBOR whiteout layer".into())
    );
    codec::verify_cid(cid, bytes)
        .map_err(|error| CompositionError::InvalidDag(error.to_string()))?;
    let manifest: Manifest<'_> = serde_ipld_dagcbor::from_slice(bytes).map_err(|error| {
        CompositionError::InvalidDag(format!("invalid whiteout layer: {error}"))
    })?;
    ensure!(
        manifest.0 == WHITEOUT_PROFILE,
        CompositionError::UnsupportedProfile("unrecognized whiteout profile".into())
    );
    ensure!(
        serde_ipld_dagcbor::to_vec(&manifest)? == bytes,
        CompositionError::InvalidDag("noncanonical whiteout layer".into())
    );
    Ok((manifest.1, validate(manifest.1, &manifest.2)?))
}

fn check_size(size: usize) -> Result<()> {
    ensure!(
        size <= MAX_BYTES,
        CompositionError::ResourceLimit("whiteout manifest exceeds 64 KiB")
    );
    Ok(())
}

fn validate(payload: Option<Cid>, paths: &[&str]) -> Result<Vec<GuestTarget>> {
    ensure!(
        payload.is_none_or(|cid| cid.codec() == 0x70
            && cid.hash().code() == 0x12
            && cid.hash().size() == 32),
        CompositionError::UnsupportedProfile("expected a Composer v1 payload CID".into())
    );
    ensure!(
        !paths.is_empty() && paths.windows(2).all(|pair| pair[0] < pair[1]),
        CompositionError::InvalidTarget(
            "whiteout paths must be nonempty and strictly sorted".into()
        )
    );
    paths
        .iter()
        .map(|&path| {
            let target = GuestTarget::new(path)?;
            ensure!(
                !target.components().is_empty(),
                CompositionError::InvalidTarget("whiteout cannot remove the root".into())
            );
            ensure!(
                !path
                    .match_indices('/')
                    .skip(1)
                    .any(|(index, _)| { paths.binary_search(&&path[..index]).is_ok() }),
                CompositionError::InvalidTarget("whiteout paths cannot overlap".into())
            );
            Ok(target)
        })
        .collect()
}

fn bounded_paths<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<&'de str>, D::Error> {
    struct Paths;

    impl<'de> Visitor<'de> for Paths {
        type Value = Vec<&'de str>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "an array of at most {MAX_PATHS} whiteout paths")
        }

        fn visit_seq<A: SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut paths = Vec::new();
            while let Some(path) = seq.next_element()? {
                if paths.len() == MAX_PATHS {
                    return Err(A::Error::custom("whiteout path count exceeds 128"));
                }
                paths.push(path);
            }
            Ok(paths)
        }
    }

    deserializer.deserialize_seq(Paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor_cid(bytes: &[u8]) -> Cid {
        Cid::new_v1(
            CODEC,
            cid::multihash::Multihash::wrap(0x12, &Sha256::digest(bytes)).unwrap(),
        )
    }

    #[test]
    fn encoding_is_canonical_and_preserves_exact_paths() {
        let (cid, bytes) = encode_whiteout_layer(None, &["/z", "/a"]).unwrap();
        assert_eq!(
            bytes,
            b"\x83\x78\x1cwetware-composer-whiteout-v1\xf6\x82\x62/a\x62/z"
        );
        assert_eq!(
            cid.to_string(),
            "bafyreibpttgcz2tvba3fexjyt3v2kc6v7kuclpyvsg7gylodslimptix4e"
        );
        assert_eq!(
            (cid, bytes.clone()),
            encode_whiteout_layer(None, &["/a", "/z"]).unwrap()
        );
        assert_eq!(
            decode(&cid, &bytes).unwrap().1,
            [
                GuestTarget::new("/a").unwrap(),
                GuestTarget::new("/z").unwrap()
            ]
        );

        let payload = Cid::new_v1(0x70, *cid.hash());
        let (cid, bytes) =
            encode_whiteout_layer(Some(payload), &["/e\u{301}", "/é", "/x y"]).unwrap();
        let (decoded_payload, paths) = decode(&cid, &bytes).unwrap();
        assert_eq!(decoded_payload, Some(payload));
        assert_eq!(
            paths.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["/e\u{301}", "/x y", "/é"]
        );
    }

    #[test]
    fn rejects_bad_paths_and_overlapping_component_prefixes() {
        for paths in [
            &[][..],
            &["/"],
            &["relative"],
            &["/a//b"],
            &["/a/.."],
            &["/a\x7f"],
            &["/a", "/a"],
            &["/a", "/a-", "/a/b"],
        ] {
            assert!(encode_whiteout_layer(None, paths).is_err(), "{paths:?}");
        }
        encode_whiteout_layer(None, &["/a", "/ab"]).unwrap();
        assert!(encode_whiteout_layer(None, &[&format!("/{}", "x".repeat(4096))]).is_err());
        assert!(encode_whiteout_layer(None, &[&"/x".repeat(129)]).is_err());
    }

    #[test]
    fn rejects_a_single_manifest_over_the_byte_limit() {
        // 128 paths of 512 bytes exceed 64 KiB in aggregate, so the encoder
        // must reject the manifest before any block exists.
        let paths: Vec<String> = (0..MAX_PATHS)
            .map(|index| format!("/{}{index:03}", "x".repeat(512)))
            .collect();
        let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        let error = encode_whiteout_layer(None, &refs).unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<CompositionError>(),
                Some(CompositionError::ResourceLimit(message)) if message.contains("64 KiB")
            ),
            "{error:#}"
        );

        // The decoder rejects the same oversized manifest even with a
        // matching CID; canonical-form verification never runs on it.
        let bytes = serde_ipld_dagcbor::to_vec(&Manifest(WHITEOUT_PROFILE, None, refs)).unwrap();
        assert!(bytes.len() > MAX_BYTES);
        let cid = descriptor_cid(&bytes);
        assert!(decode(&cid, &bytes).is_err());
    }

    #[test]
    fn rejects_unknown_profiles_and_malformed_wire_blocks() {
        let (cid, valid) = encode_whiteout_layer(None, &["/a"]).unwrap();
        let unknown = serde_ipld_dagcbor::to_vec(&Manifest("unknown", None, vec!["/a"])).unwrap();
        let error = decode(&descriptor_cid(&unknown), &unknown).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<CompositionError>(),
            Some(CompositionError::UnsupportedProfile(_))
        ));
        assert!(decode(&cid, &unknown).is_err(), "CID must match the bytes");
        assert!(encode_whiteout_layer(Some(cid), &["/a"]).is_err());

        let mut noncanonical = vec![0x98, 3];
        noncanonical.extend_from_slice(&valid[1..]);
        let mut trailing = valid.clone();
        trailing.push(0xf6);
        for bytes in [
            noncanonical,
            trailing,
            valid[..valid.len() - 1].to_vec(),
            serde_ipld_dagcbor::to_vec(&Manifest(WHITEOUT_PROFILE, None, vec!["/z", "/a"]))
                .unwrap(),
            serde_ipld_dagcbor::to_vec(&Manifest(
                WHITEOUT_PROFILE,
                None,
                vec!["/a"; MAX_PATHS + 1],
            ))
            .unwrap(),
        ] {
            assert!(
                decode(&descriptor_cid(&bytes), &bytes).is_err(),
                "{bytes:?}"
            );
        }
    }
}
