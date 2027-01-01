//! A generation is selected by an independently authorized inventory digest.
//! No mutable "current" alias. Keep the returned lease until the child exits.
use super::*;
use rustix::fs::{flock, FlockOperation};

type Hash = [u8; 32];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Linux,
}

impl Platform {
    pub fn current() -> io::Result<Self> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64") => Ok(Self::Mac),
            ("linux", "aarch64") => Ok(Self::Linux),
            _ => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "native execution requires ARM64 Linux or Apple silicon",
            )),
        }
    }

    pub fn folder(self) -> &'static str {
        match self {
            Self::Mac => "native/macos-arm64",
            Self::Linux => "native/linux-arm64",
        }
    }
}

#[derive(Debug)]
pub struct LinuxAssets {
    pub supervisor: PathBuf,
    pub cell_binary: PathBuf,
    _lease: File,
}

#[derive(Debug)]
pub struct MacAssets {
    pub boot: BootAssets,
    _lease: File,
}

fn require(condition: bool, reason: &'static str) -> io::Result<()> {
    if !condition {
        return Err(io::Error::other(reason));
    }
    Ok(())
}

fn read_inventory(dir: &File, expected: Hash, cached: bool) -> io::Result<String> {
    let file = regular(dir, "inventory")?;
    if cached {
        private(&file, 0o400)?;
    }
    let mut raw = Vec::new();
    file.take(4097).read_to_end(&mut raw)?;
    require(
        raw.len() <= 4096 && <Hash>::from(Sha256::digest(&raw)) == expected,
        "unapproved native inventory",
    )?;
    require(
        raw.is_ascii() && raw.ends_with(b"\n") && !raw.contains(&b'\r'),
        "invalid native inventory",
    )?;
    String::from_utf8(raw).map_err(io::Error::other)
}

struct Records<'a>(std::str::Lines<'a>);
impl Records<'_> {
    fn pin(&mut self, key: &str) -> io::Result<Pin> {
        let mut fields = self.0.next().unwrap_or_default().split(' ');
        require(
            fields.next() == Some(key),
            "unexpected native inventory entry",
        )?;
        let size = fields.next().unwrap_or_default();
        let bytes: u64 = size.parse().map_err(io::Error::other)?;
        require(
            (1..=64 << 20).contains(&bytes) && bytes.to_string() == size,
            "invalid native asset length",
        )?;
        let digest = fields.next().unwrap_or_default();
        let mut sha256 = [0; 32];
        hex::decode_to_slice(digest, &mut sha256).map_err(io::Error::other)?;
        require(
            hex::encode(sha256) == digest && fields.next().is_none(),
            "noncanonical asset digest",
        )?;
        Ok(Pin { bytes, sha256 })
    }
}

fn generation<A>(
    platform: Platform,
    fhs: &Path,
    cache: &Path,
    identity: Hash,
    parse: impl Fn(&mut Records<'_>) -> io::Result<A>,
    fill: impl Fn(&A, &File, &Path) -> io::Result<()>,
    verify: impl Fn(&A, &File) -> io::Result<()>,
) -> io::Result<(PathBuf, File)> {
    let parent = directory(cache)?;
    private(&parent, 0o700)?;
    flock(&parent, FlockOperation::NonBlockingLockShared)?;
    let name = format!("native-{}", hex::encode(identity));
    let decode = |raw: &str| {
        let mut records = Records(raw.lines());
        let header = format!("ww-native-v1 {}", platform.folder());
        require(
            records.0.next() == Some(header.as_str()),
            "unsupported native inventory or platform",
        )?;
        let values = parse(&mut records)?;
        require(records.0.next().is_none(), "extra native inventory entry")?;
        Ok::<A, io::Error>(values)
    };
    let dir = match openat(&parent, &name, DIRECTORY, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT) => {
            let raw = directory(&fhs.join(platform.folder()))
                .and_then(|d| read_inventory(&d, identity, false))
                .map_err(|e| {
                    io::Error::new(
                        e.kind(),
                        format!("{} inventory unavailable: {e}", platform.folder()),
                    )
                })?;
            let values = decode(&raw)?;
            publish(cache, &parent, &name, |dir, path| {
                write(
                    dir,
                    "inventory",
                    raw.as_bytes(),
                    Pin {
                        bytes: raw.len() as u64,
                        sha256: identity,
                    },
                    0o400,
                )?;
                fill(&values, dir, path)?;
                verify(&values, dir)
            })?;
            File::from(openat(&parent, &name, DIRECTORY, Mode::empty())?)
        }
        Err(e) => return Err(e.into()),
    };
    private(&dir, 0o700)?;
    let values = decode(&read_inventory(&dir, identity, true)?)?;
    verify(&values, &dir)?;
    Ok((cache.join(name), parent))
}

fn checked(dir: &File, name: &str, pin: Pin, mode: u32) -> io::Result<()> {
    let input = regular(dir, name)?;
    private(&input, mode)?;
    transfer(input, io::sink(), pin)
}

/// Staging may run on a builder for another platform. Hosts select only Platform::current().
pub fn install_linux(
    fhs: &Path,
    cache: &Path,
    inventory: Hash,
    supervisor: Hash,
    adapter: Hash,
) -> io::Result<LinuxAssets> {
    let (path, lease) = generation(
        Platform::Linux,
        fhs,
        cache,
        inventory,
        |lines| {
            let pair = [
                (
                    "ww-native-supervisor",
                    lines.pin("ww-native-supervisor")?,
                    lines.pin("ww-native-supervisor.gz")?,
                ),
                (
                    "native-cell",
                    lines.pin("native-cell")?,
                    lines.pin("native-cell.gz")?,
                ),
            ];
            require(
                pair[0].1.sha256 == supervisor && pair[1].1.sha256 == adapter,
                "unapproved Linux pair",
            )?;
            Ok(pair)
        },
        |pair, dir, path| {
            let src = directory(&fhs.join(Platform::Linux.folder()))?;
            for &(name, expanded, compressed) in pair {
                expand(&src, dir, path, name, compressed, expanded, 0o500)?;
            }
            Ok(())
        },
        |pair, dir| {
            for &(name, pin, _) in pair {
                checked(dir, name, pin, 0o500)?;
            }
            Ok(())
        },
    )?;
    Ok(LinuxAssets {
        supervisor: path.join("ww-native-supervisor"),
        cell_binary: path.join("native-cell"),
        _lease: lease,
    })
}

pub fn install_mac(
    fhs: &Path,
    cache: &Path,
    inventory: Hash,
    supervisor: Hash,
    adapter: Hash,
    archive: Hash,
) -> io::Result<MacAssets> {
    let (path, lease) = generation(
        Platform::Mac,
        fhs,
        cache,
        inventory,
        |lines| {
            for (key, digest) in [
                ("supervisor", supervisor),
                ("adapter", adapter),
                ("store", archive),
            ] {
                require(
                    lines.0.next() == Some(format!("{key} {}", hex::encode(digest)).as_str()),
                    "unapproved guest pair or store",
                )?;
            }
            Ok(Pins {
                launcher: lines.pin("vzlauncher")?,
                kernel: lines.pin("kernel")?,
                kernel_gzip: lines.pin("kernel.gz")?,
                initramfs: lines.pin("initramfs")?,
                initramfs_gzip: lines.pin("initramfs.gz")?,
            })
        },
        |pins, dir, path| fill_boot(pins, fhs, dir, path),
        |pins, dir| {
            checked(dir, "vzlauncher", pins.launcher, 0o500)?;
            checked(dir, "kernel", pins.kernel, 0o400)?;
            checked(dir, "initramfs", pins.initramfs, 0o400)?;
            check_guest(regular(dir, "initramfs")?, supervisor, adapter, archive)
        },
    )?;
    Ok(MacAssets {
        boot: BootAssets {
            launcher: path.join("vzlauncher"),
            kernel: path.join("kernel"),
            initramfs: path.join("initramfs"),
        },
        _lease: lease,
    })
}

// Accept only the fixed newc layout emitted by guest/build.py. Inspect the
// actual payloads without extracting paths or executing a guest tool.
fn check_guest(file: File, supervisor: Hash, adapter: Hash, archive: Hash) -> io::Result<()> {
    let mut bytes = Vec::new();
    file.take((64 << 20) + 1).read_to_end(&mut bytes)?;
    let mut rest = bytes.as_slice();
    let store = hex::encode(archive);
    let err = || io::Error::other("invalid guest archive");
    let layout = [
        ("dev", 0o40755, 2, 0, 0),
        ("dev/console", 0o20600, 1, 5, 1),
        ("init", 0o100755, 1, 0, 0),
        ("bin", 0o40755, 2, 0, 0),
        ("bin/ww-native-supervisor", 0o100755, 1, 0, 0),
        ("bin/native-cell", 0o100755, 1, 0, 0),
        ("TRAILER!!!", 0, 1, 0, 0),
    ];
    for (index, (name, mode, links, major, minor)) in layout.into_iter().enumerate() {
        let header = rest.get(..110).ok_or_else(err)?;
        require(&header[..6] == b"070701", "unsupported guest archive")?;
        let field = |index: usize| {
            usize::from_str_radix(
                std::str::from_utf8(&header[6 + index * 8..14 + index * 8])
                    .map_err(io::Error::other)?,
                16,
            )
            .map_err(io::Error::other)
        };
        let fields = (0..13).map(field).collect::<io::Result<Vec<_>>>()?;
        let len = fields[6];
        let name_end = 110 + name.len() + 1;
        let start = name_end.next_multiple_of(4);
        require(
            fields[0] == index + 1
                && fields[1] == mode
                && fields[2] == 0
                && fields[3] == 0
                && fields[4] == links
                && fields[5] == 0
                && fields[7] == 0
                && fields[8] == 0
                && fields[9] == major
                && fields[10] == minor
                && fields[11] == name.len() + 1
                && fields[12] == 0,
            "unexpected guest member metadata",
        )?;
        require(
            rest.get(110..110 + name.len()) == Some(name.as_bytes())
                && rest.get(110 + name.len()) == Some(&0),
            "unexpected guest member",
        )?;
        require(
            rest.get(name_end..start)
                .is_some_and(|p| p.iter().all(|&b| b == 0)),
            "invalid guest archive padding",
        )?;
        let data = rest.get(start..start + len).ok_or_else(err)?;
        let end = start + len;
        let padded = end.next_multiple_of(4);
        require(
            rest.get(end..padded)
                .is_some_and(|p| p.iter().all(|&b| b == 0)),
            "invalid guest archive padding",
        )?;
        match name {
            "init" => require(
                data.windows(64).any(|s| s == store.as_bytes())
                    && data.windows(14).any(|s| s == b"--store-sha256"),
                "stage zero store mismatch",
            )?,
            "bin/ww-native-supervisor" => require(
                <Hash>::from(Sha256::digest(data)) == supervisor,
                "guest supervisor mismatch",
            )?,
            "bin/native-cell" => require(
                <Hash>::from(Sha256::digest(data)) == adapter,
                "guest adapter mismatch",
            )?,
            _ => require(data.is_empty(), "unexpected guest data")?,
        }
        rest = rest.get(padded..).ok_or_else(err)?;
    }
    require(rest.is_empty(), "trailing guest archive")
}

/// Revoke in operator policy first. Never remove a generation in use.
/// Atomically retire the entire private set before unlinking its known files.
pub fn remove(cache: &Path, inventory: Hash) -> io::Result<()> {
    let parent = directory(cache)?;
    private(&parent, 0o700)?;
    flock(&parent, FlockOperation::NonBlockingLockExclusive)?;
    let id = hex::encode(inventory);
    let name = format!("native-{id}");
    let retired = format!(".retired-{id}");
    let purge = || -> io::Result<()> {
        let dir = match openat(&parent, &retired, DIRECTORY, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(Errno::NOENT) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        private(&dir, 0o700)?;
        for item in [
            "vzlauncher",
            "kernel",
            "initramfs",
            "ww-native-supervisor",
            "native-cell",
            "inventory",
        ] {
            match rustix::fs::unlinkat(&dir, item, rustix::fs::AtFlags::empty()) {
                Ok(()) | Err(Errno::NOENT) => (),
                Err(e) => return Err(e.into()),
            }
        }
        rustix::fs::unlinkat(&parent, &retired, rustix::fs::AtFlags::REMOVEDIR)?;
        parent.sync_all()
    };
    purge()?;
    match renameat_with(&parent, &name, &parent, &retired, RenameFlags::NOREPLACE) {
        Ok(()) => {
            parent.sync_all()?;
            purge()
        }
        Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(e.into()),
    }
}
