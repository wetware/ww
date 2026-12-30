//! A child extent must fit within one parent extent even when adjacent
//! parent IDs cover the whole requested interval.
use std::io;

pub const IDS: u32 = 65536;

/// Project an outer map onto the Cell identity range. When validating
/// the adapter's own map also require exact coverage and identity.
pub fn identity(map: &str, exact: bool) -> io::Result<String> {
    let invalid = || io::Error::other("expected mapped IDs 0..65535");
    let mut extents = Vec::new();
    for line in map.lines() {
        let mut fields = line.split_whitespace();
        let mut next = || {
            fields
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or_else(invalid)
        };
        let (start, outside, count) = (next()?, next()?, next()?);
        if fields.next().is_some() || count == 0 || outside.checked_add(count).is_none() {
            return Err(invalid());
        }
        let end = start.checked_add(count).ok_or_else(invalid)?;
        if exact && (start != outside || end > IDS) {
            return Err(invalid());
        }
        extents.push((start, end));
    }
    extents.sort_unstable();
    let mut result = String::new();
    let mut next = 0;
    for (start, end) in extents {
        if start >= IDS {
            break;
        }
        if start != next {
            return Err(invalid());
        }
        next = end.min(IDS);
        result.push_str(&format!("{start} {start} {}\n", next - start));
    }
    if next != IDS {
        return Err(invalid());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn splits_at_parent_boundaries_and_clips_excess() {
        assert_eq!(
            identity("0 501 1\n1 100000 65536", false).unwrap(),
            "0 0 1\n1 1 65535\n"
        );
        assert_eq!(
            identity("2 200000 65534\n0 90000 2", false).unwrap(),
            "0 0 2\n2 2 65534\n"
        );
        assert_eq!(identity("0 0 4294967295", false).unwrap(), "0 0 65536\n");
        assert_eq!(identity("0 655360 65536", false).unwrap(), "0 0 65536\n");
    }
    #[test]
    fn rejects_gaps_overlaps_and_invalid_extents() {
        for map in [
            "",
            "0 1 1",
            "0 1 1\n2 80000 65535",
            "0 1 2\n1 80000 65535",
            "0 1 0",
            "0 4294967295 65536",
            "0 0 65536 1",
            "0 0 65535",
        ] {
            assert!(identity(map, false).is_err(), "{map}");
        }
    }
    #[test]
    fn adapter_accepts_only_exact_identity() {
        for map in ["0 0 65536", "0 0 1\n1 1 65535"] {
            assert!(identity(map, true).is_ok());
        }
        for map in ["0 0 65537", "0 0 1\n1 2 65535", "0 0 65536\n70000 70000 1"] {
            assert!(identity(map, true).is_err());
        }
    }
}
