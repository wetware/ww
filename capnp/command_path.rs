//! Shared by the native and guest bindings. No retrieval or ambient path lookup.
use crate::system_capnp::membrane::graft_results;

/// At most 4,608 bytes of CID payload per graft.
pub const MAX_COMMAND_PATH_ENTRIES: usize = 128;

fn check_count(count: usize) -> capnp::Result<()> {
    if count > MAX_COMMAND_PATH_ENTRIES {
        return Err(capnp::Error::failed("too many command directories".into()));
    }
    Ok(())
}

fn check_directory(bytes: &[u8]) -> capnp::Result<()> {
    // Composer supports DAG-PB with SHA2-256. CIDv0 implies DAG-PB.
    // These fixed prefixes also exclude non-minimal varints and trailing data.
    // Only verified retrieval can establish the UnixFS node kind.
    let hash = bytes.strip_prefix(&[1, 0x70]).unwrap_or(bytes);
    if hash.len() != 34 || !hash.starts_with(&[0x12, 32]) {
        return Err(capnp::Error::failed("invalid command directory CID".into()));
    }
    Ok(())
}

/// Copy checked locators in policy order without retaining any capabilities.
pub fn command_path(graft: graft_results::Reader<'_>) -> capnp::Result<Vec<Vec<u8>>> {
    let path = graft.get_command_path()?;
    check_count(path.len() as usize)?;
    path.iter()
        .map(|cid| {
            let bytes = cid.get_bytes()?;
            check_directory(bytes)?;
            Ok(bytes.to_vec())
        })
        .collect()
}

/// Validate the entire selection before writing any entry. Never truncate or reorder.
pub fn set_command_path(graft: graft_results::Builder<'_>, path: &[Vec<u8>]) -> capnp::Result<()> {
    check_count(path.len())?;
    for bytes in path {
        check_directory(bytes)?;
    }
    if !path.is_empty() || graft.has_command_path() {
        let count = path.len() as u32;
        let mut entries = graft.init_command_path(count);
        for (index, cid) in (0..count).zip(path) {
            entries.reborrow().get(index).set_bytes(cid);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_path_preserves_versions_order_and_duplicates_at_limit() -> capnp::Result<()> {
        let mut message = capnp::message::Builder::new_default();
        let mut grant = message.init_root::<graft_results::Builder<'_>>();
        assert!(command_path(grant.reborrow_as_reader())?.is_empty());
        let v0 = [vec![0x12, 32], vec![7; 32]].concat();
        let v1 = [vec![1, 0x70], v0.clone()].concat();
        let mut path = vec![v1; MAX_COMMAND_PATH_ENTRIES];
        path[1] = v0;
        set_command_path(grant.reborrow(), &path)?;
        assert_eq!(command_path(grant.reborrow_as_reader())?, path);
        set_command_path(grant.reborrow(), &[])?;
        assert!(command_path(grant.into_reader())?.is_empty());
        Ok(())
    }

    #[test]
    fn command_path_rejects_bad_entries_and_overflow_on_both_boundaries() -> capnp::Result<()> {
        let valid = [vec![1, 0x70, 0x12, 32], vec![7; 32]].concat();
        let mut cases = vec![vec![valid.clone(); MAX_COMMAND_PATH_ENTRIES + 1]];
        for bad in [
            vec![],
            valid[..35].to_vec(),
            [valid.clone(), vec![0]].concat(),
            [vec![0x81, 0], valid[1..].to_vec()].concat(),
            [vec![1, 0x55], valid[2..].to_vec()].concat(),
            [vec![1, 0x70, 0x1e], valid[3..].to_vec()].concat(),
            vec![0; 8192],
        ] {
            cases.push(vec![valid.clone(), bad]);
        }
        for path in cases {
            let mut message = capnp::message::Builder::new_default();
            let mut grant = message.init_root::<graft_results::Builder<'_>>();
            assert!(set_command_path(grant.reborrow(), &path).is_err());
            assert!(!grant.has_command_path());
            let mut entries = grant.reborrow().init_command_path(path.len() as u32);
            for (index, bytes) in path.iter().enumerate() {
                entries.reborrow().get(index as u32).set_bytes(bytes);
            }
            assert!(command_path(grant.into_reader()).is_err());
        }
        Ok(())
    }
}
