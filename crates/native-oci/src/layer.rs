use crate::{stage::Budget, DescriptorRecord};
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom, Write};
use tar::{Archive, Builder, EntryType, Header, PaxExtensions};

#[derive(Default)]
pub(crate) struct Tree {
    nodes: BTreeMap<String, Node>,
    root: Option<Node>,
}

#[derive(Clone, Copy, PartialEq)]
struct Metadata {
    mode: u32,
    uid: u64,
    gid: u64,
    mtime: u64,
}

struct Node {
    meta: Metadata,
    kind: Kind,
}

enum Kind {
    Directory,
    // Absolute position in the append-only spool. Even an empty file has a
    // unique offset. A hard link retains this identity across replacement.
    File { offset: u64, size: u64 },
    Symlink(Vec<u8>),
}

fn path(raw: &[u8], directory: bool) -> Result<String> {
    let name = std::str::from_utf8(raw)?;
    if directory && matches!(name, "." | "./") {
        return Ok(String::new());
    }
    let name = name.strip_prefix("./").unwrap_or(name);
    let name = if directory {
        name.strip_suffix('/').unwrap_or(name)
    } else {
        name
    };
    ensure!(
        name.len() <= 180
            && name.split('/').count() <= 32
            && name.split('/').all(|c| !matches!(c, "" | "." | "..")
                && !c.contains('\\')
                && !c.chars().any(char::is_control)),
        "invalid archive path"
    );
    Ok(name.to_owned())
}

// Inspect extension records explicitly. Automatic extension processing can
// consume records without charging them or reporting unsupported metadata.
#[derive(Default)]
struct Overrides {
    path: Option<Vec<u8>>,
    link: Option<Vec<u8>>,
}

impl Overrides {
    fn parse(entry: impl Read) -> Result<Self> {
        let bytes = crate::bounded(entry, 4096)?;
        ensure!(
            bytes.ends_with(b"\n")
                && !bytes.starts_with(b"\n")
                && !bytes.windows(2).any(|s| s == b"\n\n"),
            "invalid PAX record"
        );
        let mut fields = Self::default();
        for field in PaxExtensions::new(&bytes) {
            let field = field?;
            let slot = match field.key()? {
                "path" => &mut fields.path,
                "linkpath" => &mut fields.link,
                _ => anyhow::bail!("unsupported PAX metadata"),
            };
            let value = field.value_bytes();
            ensure!(
                slot.is_none() && !value.is_empty() && !value.contains(&0),
                "invalid PAX field"
            );
            *slot = Some(value.to_vec());
        }
        Ok(fields)
    }
}

fn validate_header(h: &Header) -> Result<()> {
    let raw = h.as_old();
    ensure!(
        [raw.uid[0], raw.gid[0], raw.mtime[0], raw.size[0]]
            .iter()
            .all(u8::is_ascii),
        "unsupported binary tar metadata"
    );
    let (major, minor) = if let Some(gnu) = h.as_gnu() {
        // GNU uses the ustar prefix area for extra timestamps, sparse
        // extents and multi-volume state. None has a store representation.
        let start = std::mem::offset_of!(tar::GnuHeader, atime);
        ensure!(
            h.as_bytes()[start..].iter().all(|&b| b == 0),
            "unsupported GNU metadata"
        );
        (gnu.dev_major, gnu.dev_minor)
    } else {
        let ustar = h.as_ustar().context("unsupported tar header")?;
        (ustar.dev_major, ustar.dev_minor)
    };
    ensure!(
        major
            .into_iter()
            .chain(minor)
            .all(|b| matches!(b, 0 | b'0' | b' ')),
        "unsupported device metadata"
    );
    Ok(())
}

impl Tree {
    pub fn apply(
        &mut self,
        input: impl Read,
        base: u64,
        length: u64,
        budget: &mut Budget,
    ) -> Result<()> {
        let mut archive = Archive::new(input.take(length));
        let mut names = BTreeSet::new();
        let mut additions: BTreeMap<String, Node> = BTreeMap::new();
        let mut pending = None;
        for entry in archive.entries()?.raw(true) {
            let entry = entry?;
            budget.record()?;
            let h = entry.header();
            validate_header(h)?;
            let ty = h.entry_type();
            let size = entry.size();
            ensure!(
                size <= budget.file_limit() && entry.raw_file_position() + size <= length,
                "tar file size limit or truncated entry"
            );
            if ty == EntryType::XHeader {
                ensure!(pending.is_none(), "stacked PAX records");
                pending = Some(Overrides::parse(entry)?);
                continue;
            }
            let fields = pending.take().unwrap_or_default();
            let raw_path = entry.path_bytes();
            let name = path(fields.path.as_deref().unwrap_or(&raw_path), ty.is_dir())?;
            ensure!(names.insert(name.clone()), "duplicate archive path");
            let (prefix, leaf) = name
                .rsplit_once('/')
                .map_or(("", name.as_str()), |(p, l)| (p, l));
            ensure!(
                !prefix.split('/').any(|p| p.starts_with(".wh.")),
                "whiteout ancestor"
            );
            let meta = Metadata {
                mode: h.mode()?,
                uid: h.uid()?,
                gid: h.gid()?,
                mtime: h.mtime()?,
            };
            ensure!(
                meta.mode & !0o7777 == 0 && (budget.preserve_setid() || meta.mode & 0o6000 == 0),
                "unsupported permissions"
            );
            ensure!(
                meta.uid < 1 << 21 && meta.gid < 1 << 21 && meta.mtime < 1 << 33,
                "metadata exceeds ustar octal fields"
            );
            let raw_link = h.link_name_bytes();
            let link = fields.link.as_deref().or(raw_link.as_deref());
            ensure!(
                (ty.is_symlink() || ty.is_hard_link()) == link.is_some(),
                "invalid link metadata"
            );

            budget.metadata(name.len(), link.map_or(0, <[u8]>::len))?;

            // Only lower layers are visible to whiteouts in this pass.
            if let Some(target) = leaf.strip_prefix(".wh.") {
                ensure!(ty.is_file() && size == 0, "invalid whiteout");
                if leaf == ".wh..wh..opq" {
                    self.remove_children(prefix);
                } else {
                    ensure!(
                        !matches!(target, "" | "." | "..") && !target.starts_with(".wh."),
                        "invalid whiteout target"
                    );
                    let target = if prefix.is_empty() {
                        target.to_owned()
                    } else {
                        format!("{prefix}/{target}")
                    };
                    self.nodes.remove(&target);
                    self.remove_children(&target);
                }
                continue;
            }
            let kind = match ty {
                EntryType::Directory if size == 0 => Kind::Directory,
                EntryType::Regular => Kind::File {
                    offset: base + entry.raw_file_position(),
                    size,
                },
                EntryType::Symlink if size == 0 && meta.mode == 0o777 => {
                    let target = link.context("missing symlink target")?;
                    ensure!(target.len() <= 100, "unsupported long link");
                    Kind::Symlink(target.to_vec())
                }
                EntryType::Link if size == 0 => {
                    let target = path(link.context("missing hardlink target")?, false)?;
                    let prior = additions
                        .get(&target)
                        .context("expected earlier same-layer hardlink target")?;
                    ensure!(prior.meta == meta, "hardlink metadata mismatch");
                    let Kind::File { offset, size } = prior.kind else {
                        anyhow::bail!("invalid hardlink target")
                    };
                    Kind::File { offset, size }
                }
                _ => anyhow::bail!("unsupported tar entry or metadata at {name}"),
            };
            if name.is_empty() {
                self.root = Some(Node { meta, kind });
            } else {
                additions.insert(name, Node { meta, kind });
            }
        }
        ensure!(pending.is_none(), "dangling PAX record");
        // tar consumes the first zero header. Require at least one more and
        // reject any non-zero payload hidden behind the terminator.
        let mut tail = archive.into_inner();
        ensure!(
            length.is_multiple_of(512) && tail.limit() >= 512,
            "invalid tar terminator"
        );
        let mut buf = [0; 8192];
        while tail.limit() > 0 {
            budget.check()?;
            let n = tail.read(&mut buf)?;
            ensure!(
                n > 0 && buf[..n].iter().all(|b| *b == 0),
                "invalid tar padding"
            );
        }

        // Lexical order visits a directory before any of its descendants.
        for (name, node) in additions {
            if let Some((parent, _)) = name.rsplit_once('/') {
                ensure!(
                    matches!(
                        self.nodes.get(parent).map(|p| &p.kind),
                        Some(Kind::Directory)
                    ),
                    "missing directory or link traversal at {parent}"
                );
            }
            if !matches!(node.kind, Kind::Directory) {
                self.remove_children(&name);
            }
            self.nodes.insert(name, node);
        }
        Ok(())
    }

    fn remove_children(&mut self, parent: &str) {
        if parent.is_empty() {
            self.nodes.clear();
            return;
        }
        let prefix = format!("{parent}/");
        let keys: Vec<_> = self
            .nodes
            .range(prefix.clone()..)
            .take_while(|(k, _)| k.starts_with(&prefix))
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            self.nodes.remove(&key);
        }
    }

    pub fn archive(
        self,
        record: &DescriptorRecord,
        spool: &mut (impl Read + Seek),
        sink: impl Write,
    ) -> Result<()> {
        // The supervisor counts rootfs, the image root, images and the
        // descriptor as entries too. Layer records have a separate budget.
        ensure!(self.nodes.len() + 4 <= 32_768, "store entry limit");
        let bytes = serde_json::to_vec_pretty(record)?;
        ensure!(bytes.len() <= crate::JSON_LIMIT, "store descriptor limit");
        let mut out = Builder::new(sink);
        let directory = Metadata {
            uid: 0,
            gid: 0,
            mode: 0o755,
            mtime: 0,
        };
        let empty_dir = |out: &mut Builder<_>, name: &str, meta: Metadata| -> Result<()> {
            let h = meta.header(name, EntryType::Directory, 0, None)?;
            out.append(&h, std::io::empty())?;
            Ok(())
        };
        empty_dir(&mut out, "rootfs", directory)?;
        empty_dir(
            &mut out,
            &record.rootfs,
            self.root.map_or(directory, |n| n.meta),
        )?;
        empty_dir(&mut out, "images", directory)?;
        // Select only surviving paths. A ustar name can use the prefix field,
        // but a link target must fit entirely in the 100-byte linkname field.
        // Keep the original lexical order unless it would emit a forward link.
        let fits = |name: &str| record.rootfs.len() + 1 + name.len() <= 100;
        let mut targets = BTreeMap::<u64, &str>::new();
        for (name, node) in &self.nodes {
            if let Kind::File { offset, .. } = node.kind {
                let target = targets.entry(offset).or_insert(name);
                if !fits(target) && fits(name) {
                    *target = name;
                }
            }
        }
        let (deferred, ready): (Vec<_>, Vec<_>) = self.nodes.iter().partition(|(name, node)| {
            matches!(node.kind, Kind::File { offset, .. } if name.as_str() < targets[&offset])
        });
        for (path, node) in ready.into_iter().chain(deferred) {
            let name = format!("{}/{path}", record.rootfs);
            let meta = node.meta;
            match node.kind {
                Kind::Directory => empty_dir(&mut out, &name, meta)?,
                Kind::Symlink(ref target) => {
                    let h = meta.header(&name, EntryType::Symlink, 0, Some(target))?;
                    out.append(&h, std::io::empty())?;
                }
                Kind::File { offset, size } => {
                    let target = targets[&offset];
                    if target != path {
                        ensure!(fits(target), "no representable hardlink target");
                        let target = format!("{}/{target}", record.rootfs);
                        let h = meta.header(&name, EntryType::Link, 0, Some(target.as_bytes()))?;
                        out.append(&h, std::io::empty())?;
                    } else {
                        let h = meta.header(&name, EntryType::Regular, size, None)?;
                        spool.seek(SeekFrom::Start(offset))?;
                        let mut data = spool.take(size);
                        out.append(&h, &mut data)?;
                        ensure!(data.limit() == 0, "short staged payload");
                    }
                }
            }
        }
        let name = format!("images/{}.json", crate::digest_hex(&record.index_digest)?);
        let h = Metadata {
            mode: 0o644,
            ..directory
        }
        .header(&name, EntryType::Regular, bytes.len() as u64, None)?;
        out.append(&h, &bytes[..])?;
        out.finish()?;
        Ok(())
    }
}

impl Metadata {
    fn header(self, name: &str, ty: EntryType, size: u64, link: Option<&[u8]>) -> Result<Header> {
        let mut h = Header::new_ustar();
        h.set_path(name)
            .with_context(|| format!("unrepresentable store path {name}"))?;
        h.set_uid(self.uid);
        h.set_gid(self.gid);
        h.set_mode(self.mode);
        h.set_mtime(self.mtime);
        h.set_entry_type(ty);
        if let Some(target) = link {
            h.set_link_name_literal(target)?;
        }
        h.set_size(size);
        h.set_cksum();
        Ok(h)
    }
}
