//! Registry reference syntax shared by local and future Host acquisition.
//! Parsing performs no network I/O and confers no acquisition authority.

use crate::digest_hex;
use anyhow::{ensure, Context, Result};
use cid::Cid;

pub const DEFAULT_REGISTRY: &str = "docker.io";

/// A classified image source. Registry strings are canonical and fully
/// qualified. An IPFS reference identifies one UnixFS directory root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reference {
    Registry(String),
    Ipfs(Cid),
}

impl Reference {
    /// Parse `/ipfs/<cid>` or an ordinary registry reference. Short names use
    /// `default_registry`, including the standard `library/` namespace.
    pub fn parse(input: &str, default_registry: &str) -> Result<Self> {
        if let Some(cid) = input.strip_prefix("/ipfs/") {
            ensure!(
                !cid.is_empty() && !cid.contains('/'),
                "expected one /ipfs/<cid> directory root"
            );
            let cid = Cid::try_from(cid).context("invalid IPFS CID")?;
            return Ok(Self::Ipfs(cid));
        }
        normalize_registry_reference(input, default_registry).map(Self::Registry)
    }
}

/// Canonicalize one registry reference without resolving tags or contacting a
/// registry. The result always carries an explicit registry, namespace, and
/// tag or SHA-256 digest.
pub fn normalize_registry_reference(input: &str, default_registry: &str) -> Result<String> {
    ensure!(
        !input.is_empty()
            && input.len() <= 512
            && !input.starts_with('/')
            && !input.contains("://")
            && !input.chars().any(|c| c.is_whitespace() || c.is_control()),
        "invalid registry reference"
    );
    let (name, suffix) = if let Some((name, digest)) = input.split_once('@') {
        ensure!(
            !name.is_empty() && !name.contains('@') && !digest.contains('@'),
            "invalid registry reference"
        );
        digest_hex(digest)?;
        (name, format!("@{digest}"))
    } else {
        let slash = input.rfind('/');
        let colon = input.rfind(':');
        if colon.is_some_and(|c| slash.is_none_or(|s| c > s)) {
            let (name, tag) = input
                .rsplit_once(':')
                .context("invalid registry reference")?;
            validate_tag(tag)?;
            (name, format!(":{tag}"))
        } else {
            (input, ":latest".to_owned())
        }
    };
    ensure!(!name.is_empty(), "invalid registry reference");
    let first = name.split('/').next().context("missing repository")?;
    let explicit = first.contains('.') || first.contains(':') || first == "localhost";
    let name = if explicit {
        name.to_owned()
    } else if name.contains('/') {
        format!("{default_registry}/{name}")
    } else {
        format!("{default_registry}/library/{name}")
    };
    let canonical = format!("{name}{suffix}");
    let repository = canonical
        .split_once('@')
        .map_or_else(
            || canonical.rsplit_once(':').map(|(repo, _)| repo),
            |(repo, _)| Some(repo),
        )
        .context("missing repository")?;
    crate::verify::repository(repository)?;
    Ok(canonical)
}

fn validate_tag(tag: &str) -> Result<()> {
    ensure!(
        (1..=128).contains(&tag.len())
            && !tag.starts_with(['.', '-'])
            && tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "invalid tag"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f";

    #[test]
    fn ordinary_registry_references_are_canonicalized() {
        for (input, expected) in [
            ("rust:bookworm", "docker.io/library/rust:bookworm"),
            ("rust", "docker.io/library/rust:latest"),
            ("myorg/app:v1", "docker.io/myorg/app:v1"),
            ("ghcr.io/org/app:v1", "ghcr.io/org/app:v1"),
            ("localhost:5000/app", "localhost:5000/app:latest"),
            ("127.0.0.1:5000/ns/app:v2", "127.0.0.1:5000/ns/app:v2"),
            (
                &format!("rust@{DIGEST}"),
                &format!("docker.io/library/rust@{DIGEST}"),
            ),
            (
                &format!("example.test/ns/image@{DIGEST}"),
                &format!("example.test/ns/image@{DIGEST}"),
            ),
        ] {
            assert_eq!(
                normalize_registry_reference(input, DEFAULT_REGISTRY).unwrap(),
                expected,
                "{input}"
            );
        }
        assert_eq!(
            normalize_registry_reference("rust:bookworm", "registry.internal").unwrap(),
            "registry.internal/library/rust:bookworm"
        );
        assert_eq!(
            normalize_registry_reference("team/app:tag", "registry.internal").unwrap(),
            "registry.internal/team/app:tag"
        );
    }

    #[test]
    fn malformed_registry_references_are_rejected() {
        for input in [
            "",
            "rust:",
            "rust:-bad",
            "rust:bad space",
            "https://example.test/repo:tag",
            "/repo:tag",
            "rust@sha256:abc",
            &format!("rust:tag@{DIGEST}"),
            &format!("rust@{DIGEST}@{DIGEST}"),
            "example.test/../repo:tag",
        ] {
            assert!(
                normalize_registry_reference(input, DEFAULT_REGISTRY).is_err(),
                "{input}"
            );
        }
    }

    #[test]
    fn ipfs_references_select_one_directory_root() {
        let cid = "bafybeiczsscdsbs7ffqz55asqdf3smv6klcw3gofszvwlyarci47bgf354";
        let Reference::Ipfs(parsed) =
            Reference::parse(&format!("/ipfs/{cid}"), DEFAULT_REGISTRY).unwrap()
        else {
            panic!("expected an IPFS reference");
        };
        assert_eq!(parsed.to_string(), cid);
        for input in ["/ipfs/", "/ipfs/not-a-cid", &format!("/ipfs/{cid}/blobs")] {
            assert!(
                Reference::parse(input, DEFAULT_REGISTRY).is_err(),
                "{input}"
            );
        }
    }
}
