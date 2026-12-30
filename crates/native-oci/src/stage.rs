//! Verified layer bytes live in one seekable spool. Only the bounded metadata
//! index and stream buffers need resident memory for a file-backed preparation.
use crate::{
    digest_hex, layer::Tree, pinned, resolve, Descriptor, DescriptorRecord, Layout, EXPANDED_LIMIT,
    GZIP, INPUT_LIMIT, JSON_LIMIT, STORE_LIMIT,
};
use anyhow::{ensure, Context, Result};
use rustix::fs::{open, Mode, OFlags};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Cursor, Read, Seek, SeekFrom, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    time::{Duration, Instant},
};

struct Limits {
    input: usize,
    expanded: u64,
    store: u64,
    file: u64,
    records: usize,
    preserve_setid: bool,
}

const SMALL: Limits = Limits {
    input: INPUT_LIMIT,
    expanded: EXPANDED_LIMIT as u64,
    store: STORE_LIMIT as u64,
    file: EXPANDED_LIMIT as u64,
    records: 16384,
    preserve_setid: false,
};
const DEVELOPMENT: Limits = Limits {
    input: 640 << 20,
    expanded: 1792 << 20,
    store: 1792 << 20,
    file: 192 << 20,
    records: 32768,
    preserve_setid: true,
};
const DISK: u64 = 3 << 30;
const INDEX_MEMORY: usize = 32 << 20;
const TIME: Duration = Duration::from_secs(180);

pub(crate) struct Budget {
    limits: Limits,
    memory: usize,
    deadline: Instant,
}
impl Budget {
    fn new(limits: Limits) -> Self {
        Self {
            limits,
            memory: INDEX_MEMORY,
            deadline: Instant::now() + TIME,
        }
    }
    pub fn check(&self) -> io::Result<()> {
        check_time(Some(self.deadline))
    }
    pub fn record(&mut self) -> Result<()> {
        self.check()?;
        // Never refund entries. Even removed paths and extension headers
        // count against the bound on heap-resident nodes and guest inodes.
        self.limits.records = self.limits.records.checked_sub(1).context("entry limit")?;
        Ok(())
    }
    // Account for tree and link index slots, duplicate detection, temporary
    // removal keys and prefixed output paths. Count discarded entries too.
    // This is a metadata budget, independent of fixed I/O buffers and JSON.
    pub fn metadata(&mut self, path: usize, link: usize) -> Result<()> {
        self.memory = self
            .memory
            .checked_sub(768 + 4 * path + link)
            .context("metadata memory limit")?;
        Ok(())
    }
    pub fn file_limit(&self) -> u64 {
        self.limits.file
    }
    pub fn preserve_setid(&self) -> bool {
        self.limits.preserve_setid
    }
}

fn check_time(deadline: Option<Instant>) -> io::Result<()> {
    if deadline.is_some_and(|t| Instant::now() >= t) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "preparation deadline",
        ));
    }
    Ok(())
}

struct Timed<R>(R, Option<Instant>);
impl<R: Read> Read for Timed<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        check_time(self.1)?;
        self.0.read(buf)
    }
}

struct Meter<W> {
    writer: W,
    remaining: u64,
    digest: Sha256,
    overflow: &'static str,
    deadline: Option<Instant>,
}

impl<W: Write> Meter<W> {
    fn new(writer: W, remaining: u64, deadline: Option<Instant>, overflow: &'static str) -> Self {
        Self {
            writer,
            remaining,
            digest: Sha256::new(),
            overflow,
            deadline,
        }
    }
    fn finish(mut self) -> Result<String> {
        self.flush()?;
        Ok(format!("sha256:{}", hex::encode(self.digest.finalize())))
    }
}

impl<W: Write> Write for Meter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        check_time(self.deadline)?;
        if data.len() as u64 > self.remaining {
            return Err(io::Error::other(self.overflow));
        }
        let n = self.writer.write(data)?;
        self.remaining -= n as u64;
        self.digest.update(&data[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

/// Verify a protected, previously prepared archive without the OCI layout.
/// Supply independently trusted length and SHA-256 pins. Use the returned
/// handle, rewound to byte zero. The caller must exclude writes throughout
/// verification and use. This authenticates bytes, not execution authority.
pub fn verify_store(mut file: File, size: u64, expected: &str) -> Result<File> {
    digest_hex(expected)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && size > 0 && size <= DEVELOPMENT.store && meta.len() == size,
        "invalid prepared store size or type"
    );
    file.rewind()?;
    let deadline = Some(Instant::now() + TIME);
    let mut digest = Meter::new(io::sink(), size, deadline, "prepared store size limit");
    let count = io::copy(&mut Timed(&mut file, deadline).take(size + 1), &mut digest)?;
    ensure!(
        count == size && digest.finish()? == expected,
        "prepared store digest mismatch"
    );
    file.rewind()?;
    Ok(file)
}

// Acquisition discards the expanded stream. Preparation keeps it private
// until both identities match, before interpreting a single tar header.
pub(crate) fn verify_layer(
    mut file: File,
    desc: &Descriptor,
    expected: &str,
    limit: u64,
    sink: impl Write,
    deadline: Option<Instant>,
) -> Result<u64> {
    let mut digest = Meter::new(
        io::sink(),
        desc.size as u64,
        deadline,
        "layer digest mismatch",
    );
    let count = io::copy(
        &mut Timed(&mut file, deadline).take(desc.size as u64 + 1),
        &mut digest,
    )?;
    ensure!(
        count == desc.size as u64 && digest.finish()? == desc.digest,
        "layer digest mismatch"
    );
    file.rewind()?;
    let input = Timed(file, deadline).take(desc.size as u64);
    let stream: Box<dyn Read> = if desc.media_type == GZIP {
        Box::new(flate2::read::MultiGzDecoder::new(input))
    } else {
        Box::new(input)
    };
    let mut output = Meter::new(sink, limit, deadline, "expanded byte limit exceeded");
    let n = io::copy(&mut stream.take(limit + 1), &mut output)?;
    ensure!(output.finish()? == expected, "layer diff ID mismatch");
    Ok(n)
}

pub(crate) fn in_memory(
    path: &Path,
    reference: &str,
    platform: &str,
    store: &mut Vec<u8>,
) -> Result<DescriptorRecord> {
    let mut budget = Budget::new(SMALL);
    let mut spool = Cursor::new(Vec::new());
    let (record, _) = build(path, reference, platform, &mut spool, store, &mut budget)?;
    Ok(record)
}

fn build(
    path: &Path,
    reference: &str,
    platform: &str,
    spool: &mut (impl Read + Write + Seek),
    output: impl Write,
    budget: &mut Budget,
) -> Result<(DescriptorRecord, String)> {
    ensure!(platform == crate::PLATFORM, "unsupported platform");
    let (_, pin) = pinned(reference)?;
    let hex = digest_hex(pin)?;
    let (mut layout, index) = Layout::open(path)?;
    let mut remaining = budget.limits.input;
    let graph = resolve(index.select(Some(pin))?, |desc| {
        remaining = remaining
            .checked_sub(desc.size)
            .context("blob byte limit")?;
        layout.blob(desc, JSON_LIMIT)
    })?;
    let mut tree = Tree::default();
    let mut base = 0;
    for (layer, diff) in graph.manifest.layers.iter().zip(&graph.diff_ids) {
        remaining = remaining
            .checked_sub(layer.size)
            .context("blob byte limit")?;
        let deadline = Some(budget.deadline);
        let n = verify_layer(
            layout.layer(layer)?,
            layer,
            diff,
            budget.limits.expanded - base,
            &mut *spool,
            deadline,
        )?;
        spool.seek(SeekFrom::Start(base))?;
        tree.apply(
            BufReader::new(Timed(&mut *spool, deadline)),
            base,
            n,
            budget,
        )
        .with_context(|| format!("layer {}", layer.digest))?;
        base += n;
        spool.seek(SeekFrom::Start(base))?;
    }
    let record = DescriptorRecord {
        reference: reference.into(),
        platform: platform.into(),
        index_digest: pin.into(),
        manifest_digest: graph.selected.digest,
        config_digest: graph.manifest.config.digest,
        layer_digests: graph
            .manifest
            .layers
            .into_iter()
            .map(|l| l.digest)
            .collect(),
        diff_ids: graph.diff_ids,
        config: graph.config,
        rootfs: format!("rootfs/{hex}"),
    };
    let mut output = Meter::new(
        output,
        budget.limits.store.min(DISK - base),
        Some(budget.deadline),
        "store or staging byte limit exceeded",
    );
    tree.archive(&record, spool, &mut output)?;
    Ok((record, output.finish()?))
}

/// Prepare a pinned local image in a dedicated private directory. The caller
/// must exclude other writers and protect the completed archive. Returns its
/// SHA-256 pin. Preserved set-ID bits and numeric IDs confer no authority.
pub fn prepare_to(
    path: &Path,
    reference: &str,
    platform: &str,
    destination: &Path,
) -> Result<String> {
    let mut budget = Budget::new(DEVELOPMENT);
    let parent = destination.parent().context("missing output directory")?;
    let name = destination.file_name().context("missing output name")?;
    ensure!(
        !name.as_encoded_bytes().starts_with(b"."),
        "reserved staging name"
    );
    let dir = File::from(open(
        parent,
        OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?);
    ensure!(
        dir.metadata()?.mode() & 0o077 == 0,
        "expected private output directory"
    );
    dir.try_lock().context("preparation busy")?;
    let partial = parent.join(".ww-oci-store-partial");
    if partial.try_exists()? {
        fs::remove_file(&partial)?;
    }
    ensure!(!destination.try_exists()?, "store already exists");
    let mut spool = tempfile::tempfile_in(parent)?;
    let mut out = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&partial)?;
    let result = (|| {
        let (_, digest) = build(path, reference, platform, &mut spool, &mut out, &mut budget)?;
        out.set_permissions(fs::Permissions::from_mode(0o400))?;
        out.sync_all()?;
        ensure!(
            spool.metadata()?.blocks() + out.metadata()?.blocks() <= DISK / 512,
            "staging block limit"
        );
        drop(out);
        budget.check()?;
        fs::hard_link(&partial, destination)?;
        Ok(digest)
    })();
    // A kill before unlink leaves only a reserved name. The next exclusive
    // writer can remove it even if publication already succeeded.
    let _ = fs::remove_file(partial);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_shot_and_streamed_digests_use_canonical_oci_sha256() {
        let expected = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(crate::sha256(b"abc"), expected);
        let mut output = Meter::new(io::sink(), 3, None, "store limit");
        output.write_all(b"a").unwrap();
        output.write_all(b"bc").unwrap();
        assert_eq!(output.finish().unwrap(), expected);
    }

    #[test]
    fn refuses_excess_before_writing_and_propagates_deadlines() {
        let mut bytes = Vec::new();
        let mut output = Meter::new(&mut bytes, 3, None, "store limit");
        output.write_all(b"abc").unwrap();
        assert!(output.write_all(b"x").is_err());
        assert_eq!(output.finish().unwrap(), crate::sha256(b"abc"));
        assert_eq!(bytes, b"abc");

        let expired = Some(Instant::now());
        let mut input = Timed(&b"x"[..], expired);
        assert_eq!(
            input.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        let mut output = Meter::new(&mut bytes, 1, expired, "store limit");
        assert_eq!(
            output.write_all(b"x").unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(bytes, b"abc");
    }

    #[test]
    fn aggregate_record_and_memory_budgets_include_removed_entries() {
        let mut layer = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_ustar();
        h.set_path(".wh.x").unwrap();
        h.set_mode(0o644);
        h.set_uid(0);
        h.set_gid(0);
        h.set_mtime(0);
        h.set_size(0);
        h.set_cksum();
        layer.append(&h, io::empty()).unwrap();
        let bytes = layer.into_inner().unwrap();
        let mut tree = Tree::default();
        for (records, memory, reason) in [
            (1, INDEX_MEMORY, "entry limit"),
            (2, 788, "metadata memory limit"),
        ] {
            let mut budget = Budget::new(Limits {
                records,
                ..DEVELOPMENT
            });
            budget.memory = memory;
            let mut apply = || tree.apply(&bytes[..], 0, bytes.len() as u64, &mut budget);
            apply().unwrap();
            assert_eq!(apply().unwrap_err().to_string(), reason);
        }
    }
}
