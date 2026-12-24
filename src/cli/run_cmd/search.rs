//! `WW_PATH` parsing and precedence. Entries remain immutable until expansion.
use anyhow::{bail, ensure, Context, Result};
use cell::resource::{classify_operand, ComponentSource};
use cid::Cid;
use std::ffi::OsStr;
use std::path::PathBuf;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SearchPath {
    Disabled,
    Patterns(Vec<PathPattern>),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PathPattern {
    Host,
    Local(PathBuf),
    Immutable {
        root: Cid,
        components: Vec<String>,
    },
    Named {
        name: String,
        components: Vec<String>,
    },
}

pub(super) fn from_env() -> Result<SearchPath> {
    parse(std::env::var_os("WW_PATH").as_deref())
}

pub(super) fn parse(value: Option<&OsStr>) -> Result<SearchPath> {
    let Some(value) = value else {
        return Ok(SearchPath::Patterns(vec![PathPattern::Host]));
    };
    if value.is_empty() {
        return Ok(SearchPath::Disabled);
    }
    let value = value.to_str().context("WW_PATH must be UTF-8")?;
    let mut patterns = Vec::new();
    for entry in value.split(':') {
        ensure!(!entry.is_empty(), "invalid WW_PATH: empty entry");
        if entry == "@host" {
            patterns.push(PathPattern::Host);
            continue;
        }
        if entry.starts_with('@') {
            bail!("invalid WW_PATH entry {entry:?}: only @host is supported");
        }
        patterns.push(
            match classify_operand(entry)
                .with_context(|| format!("invalid WW_PATH entry {entry:?}"))?
            {
                ComponentSource::Local(path) => PathPattern::Local(path),
                ComponentSource::Immutable { root, components } => {
                    PathPattern::Immutable { root, components }
                }
                ComponentSource::Named { name, components } => {
                    PathPattern::Named { name, components }
                }
            },
        );
    }
    Ok(SearchPath::Patterns(patterns))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn cid() -> Cid {
        Cid::new_v1(
            0x70,
            cid::multihash::Multihash::wrap(0x12, &[7; 32]).unwrap(),
        )
    }

    #[test]
    fn unset_and_empty_have_distinct_meaning() {
        assert_eq!(
            parse(None).unwrap(),
            SearchPath::Patterns(vec![PathPattern::Host])
        );
        assert_eq!(parse(Some(OsStr::new(""))).unwrap(), SearchPath::Disabled);
    }

    #[test]
    fn entries_expand_in_place_without_reordering() {
        let root = cid();
        let value = format!("./bin:@host:{root}:/ipfs/{root}/app:/ipns/name/dir:@host");
        assert_eq!(
            parse(Some(OsStr::new(&value))).unwrap(),
            SearchPath::Patterns(vec![
                PathPattern::Local(PathBuf::from("./bin")),
                PathPattern::Host,
                PathPattern::Immutable {
                    root,
                    components: vec![],
                },
                PathPattern::Immutable {
                    root,
                    components: vec!["app".into()],
                },
                PathPattern::Named {
                    name: "name".into(),
                    components: vec!["dir".into()],
                },
                PathPattern::Host,
            ])
        );
    }

    #[test]
    fn host_only_and_local_only_exclude_the_other_source() {
        assert_eq!(
            parse(Some(OsStr::new("@host"))).unwrap(),
            SearchPath::Patterns(vec![PathPattern::Host])
        );
        assert_eq!(
            parse(Some(OsStr::new("./local"))).unwrap(),
            SearchPath::Patterns(vec![PathPattern::Local(PathBuf::from("./local"))])
        );
    }

    #[test]
    fn invalid_entries_fail_closed() {
        for value in [
            ":@host",
            "@host:",
            "a::b",
            "@other",
            "@hosts",
            "/ipld/app",
            "/ipfs/notacid",
            "/ipns/",
        ] {
            let error = parse(Some(OsStr::new(value))).unwrap_err();
            assert!(
                error.to_string().contains("WW_PATH") || error.to_string().contains("invalid"),
                "{value}: {error:#}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_fails_closed() {
        use std::os::unix::ffi::OsStrExt;
        assert!(parse(Some(OsStr::from_bytes(&[0xff]))).is_err());
    }
}
