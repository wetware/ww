//! Host selection and trusted profile loading for native CLI commands.
use anyhow::{bail, ensure, Context, Result};
use libp2p::multiaddr::Protocol;
use libp2p::{Multiaddr, PeerId};
use std::io::Read;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};

pub(super) const DEFAULT_IPFS_URL: &str = "http://localhost:5001";
const MAX_PROFILE_BYTES: usize = 64 * 1024;
const MAX_PROFILE_NAME: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SelectionKind {
    Personal,
    Profile,
    PeerId,
    Multiaddr,
}

#[derive(Debug)]
pub(super) struct Selection {
    pub(super) kind: SelectionKind,
    pub(super) pin: Option<PeerId>,
    pub(super) addresses: Option<Vec<Multiaddr>>,
    pub(super) credential: PathBuf,
    pub(super) ipfs_url: String,
}

#[derive(Debug)]
pub(super) struct Profile {
    pub(super) peer_id: PeerId,
    pub(super) addresses: Vec<Multiaddr>,
    pub(super) credential: Option<PathBuf>,
}

pub(super) fn home_dir() -> Result<PathBuf> {
    let home =
        PathBuf::from(std::env::var_os("HOME").context("set HOME to locate ~/.ww/identity")?);
    ensure!(
        home.is_absolute(),
        "HOME must be absolute to locate ~/.ww/identity"
    );
    Ok(home)
}

pub(super) fn select(
    host: Option<&str>,
    port: NonZeroU16,
    ipfs_url: &str,
    home: &Path,
) -> Result<Selection> {
    let default_credential = home.join(".ww/identity");
    match host {
        None => Ok(Selection {
            kind: SelectionKind::Personal,
            pin: None,
            addresses: Some(vec![format!("/ip4/127.0.0.1/tcp/{port}").parse()?]),
            credential: default_credential,
            ipfs_url: ipfs_url.to_owned(),
        }),
        Some(value) if value.starts_with('/') => {
            let (peer_id, address) = parse_explicit_multiaddr(value)?;
            Ok(Selection {
                kind: SelectionKind::Multiaddr,
                pin: Some(peer_id),
                addresses: Some(vec![address]),
                credential: default_credential,
                ipfs_url: ipfs_url.to_owned(),
            })
        }
        Some(value) => match value.parse::<PeerId>() {
            Ok(peer_id) => Ok(Selection {
                kind: SelectionKind::PeerId,
                pin: Some(peer_id),
                addresses: None,
                credential: default_credential,
                ipfs_url: ipfs_url.to_owned(),
            }),
            Err(_) => {
                validate_profile_name(value)?;
                let profile = load_profile(home, value)?;
                let credential = profile
                    .credential
                    .unwrap_or_else(|| default_credential.clone());
                let addresses = (!profile.addresses.is_empty()).then_some(profile.addresses);
                Ok(Selection {
                    kind: SelectionKind::Profile,
                    pin: Some(profile.peer_id),
                    addresses,
                    credential,
                    ipfs_url: ipfs_url.to_owned(),
                })
            }
        },
    }
}

pub(super) fn load_credential(home: &Path, credential: &Path) -> Result<libp2p::identity::Keypair> {
    let display = credential
        .to_str()
        .context("login credential path is not UTF-8")?;
    let key = if credential == home.join(".ww/identity") {
        ww::keys::load(display).context(
            "cannot load ~/.ww/identity. Check the local Host identity and file permissions",
        )?
    } else {
        ww::keys::load(display).with_context(|| {
            format!(
                "cannot load login credential {}. Check the key file and permissions",
                credential.display()
            )
        })?
    };
    ww::keys::to_libp2p(&key)
}

pub(super) fn parse_explicit_multiaddr(value: &str) -> Result<(PeerId, Multiaddr)> {
    let mut address: Multiaddr = value
        .parse()
        .with_context(|| format!("invalid Host multiaddr {value:?}"))?;
    let Some(Protocol::P2p(peer_id)) = address.pop() else {
        bail!("--host multiaddr must end with /p2p/<peer-id>");
    };
    validate_transport(&address)?;
    Ok((peer_id, address))
}

// The destination has been stripped. Only relay hops can identify other peers.
fn validate_transport(address: &Multiaddr) -> Result<()> {
    ensure!(!address.is_empty(), "missing transport address before /p2p");
    let mut protocols = address.iter();
    while let Some(protocol) = protocols.next() {
        if matches!(protocol, Protocol::P2p(_)) {
            ensure!(
                matches!(protocols.next(), Some(Protocol::P2pCircuit)),
                "intermediate /p2p must precede /p2p-circuit"
            );
        }
    }
    Ok(())
}

pub(super) fn validate_profile_name(name: &str) -> Result<()> {
    ensure!(!name.is_empty(), "Host profile name cannot be empty");
    ensure!(
        name.len() <= MAX_PROFILE_NAME,
        "Host profile name {name:?} exceeds {MAX_PROFILE_NAME} bytes"
    );
    ensure!(
        !name.starts_with('.') && !name.contains(".."),
        "Host profile name {name:?} must not start with . or contain .."
    );
    ensure!(
        name.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')),
        "Host profile name {name:?} must use ASCII letters, digits, -, _, or ."
    );
    Ok(())
}

pub(super) fn load_profile(home: &Path, name: &str) -> Result<Profile> {
    validate_profile_name(name)?;
    ensure!(
        home.is_absolute(),
        "HOME must be absolute to locate ~/.ww/hosts"
    );
    let path = home.join(".ww/hosts").join(name);
    let mut file = open_profile_file(home, name)
        .with_context(|| format!("open Host profile {}", path.display()))?;
    let mut content = String::new();
    file.by_ref()
        .take(MAX_PROFILE_BYTES as u64 + 1)
        .read_to_string(&mut content)
        .with_context(|| format!("read Host profile {}", path.display()))?;
    ensure!(
        content.len() <= MAX_PROFILE_BYTES,
        "Host profile {} exceeds {MAX_PROFILE_BYTES} bytes",
        path.display()
    );
    parse_profile(&content, home)
        .with_context(|| format!("invalid Host profile {}", path.display()))
}

#[cfg(unix)]
fn open_profile_file(home: &Path, name: &str) -> Result<std::fs::File> {
    use nix::fcntl::{open, openat, OFlag};
    use nix::sys::stat::Mode;
    use std::fs::File;

    let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK;
    let directory = flags | OFlag::O_DIRECTORY;
    // Keep each checked directory open until the next component is open.
    let mut parent = File::from(open(home, directory, Mode::empty())?);
    let mut path = home.to_owned();
    // SAFETY: geteuid takes no pointers.
    let uid = unsafe { libc::geteuid() };
    for component in [".ww", "hosts"] {
        path.push(component);
        parent = File::from(openat(&parent, component, directory, Mode::empty())?);
        validate_profile_dir_metadata(&parent.metadata()?, &path, uid)?;
    }
    let file = File::from(openat(&parent, name, flags, Mode::empty())?);
    validate_profile_file_metadata(&file.metadata()?, &path.join(name), uid)?;
    Ok(file)
}

#[cfg(not(unix))]
fn open_profile_file(_: &Path, _: &str) -> Result<std::fs::File> {
    bail!("Host profile ownership and permission checks require Unix")
}

#[cfg(unix)]
fn validate_profile_dir_metadata(
    metadata: &std::fs::Metadata,
    path: &Path,
    expected_uid: u32,
) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    ensure!(
        metadata.is_dir()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == expected_uid
            && metadata.mode() & 0o022 == 0,
        "Host profile directory {} must be a directory owned by this user without symlinks and must not be writable by group or others",
        path.display()
    );
    Ok(())
}

#[cfg(unix)]
fn validate_profile_file_metadata(
    metadata: &std::fs::Metadata,
    path: &Path,
    expected_uid: u32,
) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.uid() == expected_uid
            && metadata.mode() & 0o022 == 0,
        "Host profile {} must be a regular file without hardlinks owned by this user and must not be writable by group or others",
        path.display()
    );
    Ok(())
}

pub(super) fn parse_profile(content: &str, home: &Path) -> Result<Profile> {
    let mut peer_id: Option<PeerId> = None;
    let mut raw_addresses = Vec::new();
    let mut credential: Option<PathBuf> = None;
    for (index, line) in content.lines().enumerate() {
        let line_number = index + 1;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .with_context(|| format!("line {line_number}: expected key=value"))?;
        let key = key.trim();
        let value = value.trim();
        ensure!(
            !key.is_empty(),
            "line {line_number}: profile key cannot be empty"
        );
        match key {
            "peer_id" => {
                ensure!(peer_id.is_none(), "line {line_number}: duplicate peer_id");
                ensure!(
                    !value.is_empty(),
                    "line {line_number}: peer_id cannot be empty"
                );
                peer_id =
                    Some(value.parse::<PeerId>().with_context(|| {
                        format!("line {line_number}: invalid peer_id {value:?}")
                    })?);
            }
            "address" => {
                ensure!(
                    !value.is_empty(),
                    "line {line_number}: address cannot be empty"
                );
                raw_addresses.push((line_number, value.to_owned()));
            }
            "credential" => {
                ensure!(
                    credential.is_none(),
                    "line {line_number}: duplicate credential"
                );
                credential = Some(parse_credential_path(value, home, line_number)?);
            }
            other => bail!("line {line_number}: unknown Host profile key {other:?}"),
        }
    }
    let peer_id = peer_id.context("missing required peer_id")?;
    let mut addresses = Vec::with_capacity(raw_addresses.len());
    for (line_number, raw) in raw_addresses {
        let address = parse_pinned_address(&raw, &peer_id)
            .with_context(|| format!("line {line_number}: invalid Host profile address"))?;
        addresses.push(address);
    }
    Ok(Profile {
        peer_id,
        addresses,
        credential,
    })
}

fn parse_credential_path(value: &str, home: &Path, line_number: usize) -> Result<PathBuf> {
    ensure!(
        !value.is_empty(),
        "line {line_number}: credential cannot be empty"
    );
    let path = if let Some(rest) = value.strip_prefix("~/") {
        ensure!(
            !rest.is_empty() && !rest.starts_with('/'),
            "line {line_number}: expected a relative credential path after ~/"
        );
        home.join(rest)
    } else {
        PathBuf::from(value)
    };
    ensure!(
        path.is_absolute(),
        "line {line_number}: credential path must be absolute or start with ~/"
    );
    Ok(path)
}

fn parse_pinned_address(value: &str, peer_id: &PeerId) -> Result<Multiaddr> {
    let mut address: Multiaddr = value
        .parse()
        .with_context(|| format!("invalid multiaddr {value:?}"))?;
    if let Some(Protocol::P2p(address_peer)) = address.iter().last() {
        ensure!(
            address_peer == *peer_id,
            "address /p2p/{address_peer} does not match Host PeerID {peer_id}"
        );
        address.pop();
    }
    validate_transport(&address)?;
    Ok(address)
}

pub(super) async fn resolve_peer(ipfs_url: &str, peer_id: &PeerId) -> Result<Vec<Multiaddr>> {
    let client = ww::ipfs::HttpClient::new(ipfs_url.to_owned());
    // Keep endpoint credentials out of CLI errors, including the HTTP error chain.
    let raw = client.find_peer(peer_id).await.map_err(|error| {
        anyhow::anyhow!("cannot resolve Host PeerID {peer_id} through Kubo: {error}")
    })?;
    discovered_addresses(raw, peer_id)
}

fn discovered_addresses(raw: Vec<String>, peer_id: &PeerId) -> Result<Vec<Multiaddr>> {
    let mut addresses = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for hint in raw {
        // A malformed or misdirected hint must not discard other candidates.
        if let Ok(address) = parse_pinned_address(&hint, peer_id) {
            if seen.insert(address.clone()) {
                addresses.push(address);
            }
        }
    }
    ensure!(
        !addresses.is_empty(),
        "Kubo returned no usable addresses for Host PeerID {peer_id}"
    );
    Ok(addresses)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn profile_home() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        std::fs::create_dir(&home).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        let hosts = home.join(".ww/hosts");
        std::fs::create_dir_all(&hosts).unwrap();
        std::fs::set_permissions(home.join(".ww"), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&hosts, std::fs::Permissions::from_mode(0o700)).unwrap();
        (directory, home)
    }

    fn write_profile(home: &Path, name: &str, content: &str) -> PathBuf {
        let path = home.join(".ww/hosts").join(name);
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    fn peer(seed: u8) -> PeerId {
        let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
        ww::keys::to_libp2p(&key).unwrap().public().to_peer_id()
    }

    #[test]
    fn profile_parses_peer_addresses_and_credential() {
        let (_directory, home) = profile_home();
        let target = peer(1);
        let content = format!(
            "# office\npeer_id={target}\naddress=/ip4/127.0.0.1/tcp/2025\naddress=/ip4/127.0.0.1/tcp/2026/p2p/{target}\ncredential=~/.ww/credentials/office\n"
        );
        let profile = parse_profile(&content, &home).unwrap();
        assert_eq!(profile.peer_id, target);
        assert_eq!(
            profile.addresses,
            vec![
                "/ip4/127.0.0.1/tcp/2025".parse().unwrap(),
                "/ip4/127.0.0.1/tcp/2026".parse().unwrap()
            ]
        );
        assert_eq!(
            profile.credential,
            Some(home.join(".ww/credentials/office"))
        );
    }

    #[test]
    fn profile_rejects_malformed_content() {
        let (_directory, home) = profile_home();
        let target = peer(2);
        let other = peer(3);
        for content in [
            "address=/ip4/127.0.0.1/tcp/2025\n".to_string(), // missing peer_id
            format!("peer_id={target}\npeer_id={other}\n"),
            format!("peer_id={target}\nunknown=value\n"),
            format!("peer_id={target}\ncredential=/tmp/a\ncredential=/tmp/b\n"),
            format!("peer_id={target}\naddress=/ip4/127.0.0.1/tcp/2025/p2p/{other}\n"),
            format!(
                "peer_id={target}\naddress=/ip4/127.0.0.1/tcp/2025/p2p/{target}/p2p/{target}\n"
            ),
            format!("peer_id={target}\naddress=/ip4/127.0.0.1/tcp/2025\naddress\n"),
            "peer_id=not-a-peer\n".to_string(),
            format!("peer_id={target}\ncredential=~\n"),
            format!("peer_id={target}\ncredential=~/\n"),
            format!("peer_id={target}\ncredential=~//tmp/key\n"),
            format!("peer_id={target}\ncredential=relative/key\n"),
            format!("peer_id={target}\naddress=\n"),
        ] {
            assert!(
                parse_profile(&content, &home).is_err(),
                "malformed profile accepted: {content:?}"
            );
        }
    }

    #[test]
    fn profile_names_reject_traversal_and_unsafe_values() {
        for name in [
            "",
            ".",
            "..",
            ".hidden",
            "../escape",
            "a/b",
            "a\\b",
            "a b",
            "a\0b",
        ] {
            assert!(validate_profile_name(name).is_err(), "{name:?}");
        }
        for name in ["office", "lab-1", "host_2", "a.b"] {
            assert!(validate_profile_name(name).is_ok(), "{name:?}");
        }
    }

    #[test]
    fn explicit_multiaddr_requires_terminal_peer() {
        let target = peer(4);
        let value = format!("/ip4/127.0.0.1/tcp/2025/p2p/{target}");
        let (pin, address) = parse_explicit_multiaddr(&value).unwrap();
        assert_eq!(pin, target);
        assert_eq!(address, "/ip4/127.0.0.1/tcp/2025".parse().unwrap());
        for bad in [
            "/ip4/127.0.0.1/tcp/2025".to_string(),
            format!("/p2p/{target}"),
            format!("/ip4/127.0.0.1/tcp/2025/p2p/{target}/p2p/{target}"),
        ] {
            assert!(parse_explicit_multiaddr(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn relay_and_untrusted_hints_preserve_the_destination_pin() {
        let target = peer(4);
        let relay = peer(5);
        let direct = "/ip4/127.0.0.1/tcp/2025";
        let circuit = format!("{direct}/p2p/{relay}/p2p-circuit");
        let explicit = format!("{circuit}/p2p/{target}");
        let (pin, route) = parse_explicit_multiaddr(&explicit).unwrap();
        assert_eq!(pin, target);
        assert_eq!(route.to_string(), circuit);
        assert_eq!(parse_pinned_address(&circuit, &pin).unwrap(), route);
        let bad = vec!["invalid".into(), format!("{direct}/p2p/{relay}")];
        assert!(discovered_addresses(bad.clone(), &pin).is_err());
        let mut hints = bad;
        hints.extend([explicit, direct.into(), format!("{direct}/p2p/{target}")]);
        assert_eq!(
            discovered_addresses(hints, &pin).unwrap(),
            vec![route, direct.parse().unwrap()]
        );
    }

    #[test]
    fn profile_loading_rejects_symlinks_ownership_and_writable_paths() {
        use std::os::unix::fs::symlink;
        let (directory, home) = profile_home();
        let target = peer(5);
        let content = format!("peer_id={target}\naddress=/ip4/127.0.0.1/tcp/2025\n");
        let path = write_profile(&home, "office", &content);
        assert!(load_profile(&home, "office").is_ok());

        // Unexpected ownership rejects both profile file and directory.
        let uid = unsafe { libc::geteuid() };
        let file_metadata = std::fs::symlink_metadata(&path).unwrap();
        assert!(validate_profile_file_metadata(&file_metadata, &path, uid).is_ok());
        assert!(
            validate_profile_file_metadata(&file_metadata, &path, uid.wrapping_add(1)).is_err()
        );
        let dir = home.join(".ww/hosts");
        let dir_metadata = std::fs::symlink_metadata(&dir).unwrap();
        assert!(validate_profile_dir_metadata(&dir_metadata, &dir, uid).is_ok());
        assert!(validate_profile_dir_metadata(&dir_metadata, &dir, uid.wrapping_add(1)).is_err());

        // group/world-writable profile file
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o620)).unwrap();
        assert!(load_profile(&home, "office").is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

        // symlink profile
        let linked = home.join(".ww/hosts/linked");
        symlink(&path, &linked).unwrap();
        assert!(load_profile(&home, "linked").is_err());

        // hardlinked profile
        let hard = home.join(".ww/hosts/hard");
        std::fs::hard_link(&path, &hard).unwrap();
        assert!(load_profile(&home, "hard").is_err());
        std::fs::remove_file(&hard).unwrap();

        // non-regular profile (directory)
        std::fs::create_dir(home.join(".ww/hosts/directory")).unwrap();
        assert!(load_profile(&home, "directory").is_err());

        // writable hosts directory
        std::fs::set_permissions(
            home.join(".ww/hosts"),
            std::fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        assert!(load_profile(&home, "office").is_err());
        std::fs::set_permissions(
            home.join(".ww/hosts"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();

        // symlinked hosts directory
        let moved = home.join(".ww/hosts-real");
        std::fs::rename(home.join(".ww/hosts"), &moved).unwrap();
        symlink(&moved, home.join(".ww/hosts")).unwrap();
        assert!(load_profile(&home, "office").is_err());

        std::fs::remove_file(&dir).unwrap();
        std::fs::rename(&moved, &dir).unwrap();
        let other = home.join("ww-real");
        std::fs::rename(home.join(".ww"), &other).unwrap();
        symlink(&other, home.join(".ww")).unwrap();
        assert!(load_profile(&home, "office").is_err());
        std::fs::remove_file(home.join(".ww")).unwrap();
        std::fs::rename(other, home.join(".ww")).unwrap();
        let alias = directory.path().join("alias");
        symlink(&home, &alias).unwrap();
        assert!(load_profile(&alias, "office").is_err());
    }

    #[test]
    fn selection_uses_default_credential_and_explicit_addresses_without_kubo() {
        let (_directory, home) = profile_home();
        let target = peer(6);
        let content = format!("peer_id={target}\naddress=/ip4/127.0.0.1/tcp/3025\n");
        write_profile(&home, "office", &content);
        let selection = select(
            Some("office"),
            NonZeroU16::new(2025).unwrap(),
            "http://example.invalid",
            &home,
        )
        .unwrap();
        assert_eq!(selection.kind, SelectionKind::Profile);
        assert_eq!(selection.pin, Some(target));
        assert_eq!(
            selection.addresses,
            Some(vec!["/ip4/127.0.0.1/tcp/3025".parse().unwrap()])
        );
        assert_eq!(selection.credential, home.join(".ww/identity"));

        let bare = select(
            Some(&target.to_string()),
            NonZeroU16::new(2025).unwrap(),
            "http://example.invalid",
            &home,
        )
        .unwrap();
        assert_eq!(bare.kind, SelectionKind::PeerId);
        assert_eq!(bare.addresses, None);
        assert_eq!(bare.ipfs_url, "http://example.invalid");

        let personal = select(
            None,
            NonZeroU16::new(3025).unwrap(),
            "http://example.invalid",
            &home,
        )
        .unwrap();
        assert_eq!(personal.kind, SelectionKind::Personal);
        assert_eq!(personal.pin, None);
        assert_eq!(
            personal.addresses,
            Some(vec!["/ip4/127.0.0.1/tcp/3025".parse().unwrap()])
        );
    }
}
