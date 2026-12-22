//! Test-only declaration observations over authenticated resolver evidence.
use super::{resolver::Evidence, SnapshotIdentity};
use anyhow::{ensure, Context, Result};
use glia_frontend::{parse_file, DiagnosticKind, Span};

#[derive(Debug, PartialEq, Eq)]
enum Syntax {
    Declaration {
        binder: String,
        binder_span: Span,
        declaration_span: Span,
    },
    Diagnostic {
        kind: DiagnosticKind,
        span: Span,
    },
}

#[derive(Debug, PartialEq, Eq)]
struct SourceRevision<'a> {
    logical_name: &'a str,
    signed_path: &'a str,
    digest: [u8; 32],
    bytes: &'a [u8],
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Observation<'a> {
    snapshot: &'a SnapshotIdentity,
    source: SourceRevision<'a>,
    syntax: Syntax,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Mismatch {
    Snapshot,
    SourceRevision,
    Declaration,
}

impl Observation<'_> {
    pub(super) fn check(&self, observed: &Observation<'_>) -> Result<(), Mismatch> {
        if self.snapshot != observed.snapshot {
            return Err(Mismatch::Snapshot);
        }
        if self.source != observed.source {
            return Err(Mismatch::SourceRevision);
        }
        if self.syntax != observed.syntax {
            return Err(Mismatch::Declaration);
        }
        Ok(())
    }
}

pub(super) fn observe<'a>(evidence: &Evidence<'a>) -> Result<Observation<'a>> {
    let source = std::str::from_utf8(evidence.bytes)?;
    let syntax = match parse_file(source) {
        Ok(file) => {
            let mut definitions = file.definitions();
            let definition = definitions.next().context("missing fixture declaration")?;
            ensure!(
                definitions.next().is_none(),
                "multiple fixture declarations"
            );
            Syntax::Declaration {
                binder: definition.binder.value.clone().context("missing binder")?,
                binder_span: definition.binder.span.clone(),
                declaration_span: definition.span,
            }
        }
        Err(error) => Syntax::Diagnostic {
            kind: error.kind,
            span: error.span,
        },
    };
    Ok(Observation {
        snapshot: evidence.identity,
        source: SourceRevision {
            logical_name: evidence.name,
            signed_path: evidence.signed_path,
            digest: evidence.digest,
            bytes: evidence.bytes,
        },
        syntax,
    })
}

pub(super) fn replacement_controls(
    leaf_a: &Evidence<'_>,
    leaf_b: &Evidence<'_>,
    a: &Observation<'_>,
    b: &Observation<'_>,
) -> Result<()> {
    let Syntax::Declaration {
        binder,
        binder_span,
        declaration_span,
    } = &a.syntax
    else {
        anyhow::bail!("expected a parsed Leaf declaration: {:?}", a.syntax);
    };
    assert_eq!(binder, "value");
    assert_eq!(&leaf_a.bytes[binder_span.clone()], b"value");
    assert_eq!(&leaf_b.bytes[binder_span.clone()], b"value");
    assert_eq!(&leaf_a.bytes[declaration_span.clone()], b"let value = 1");
    assert_eq!(&leaf_b.bytes[declaration_span.clone()], b"let value = 2");
    assert_eq!(a.syntax, b.syntax);
    assert_eq!(a.source.logical_name, b.source.logical_name);
    assert_eq!(a.source.signed_path, b.source.signed_path);
    assert_ne!(a.source.digest, b.source.digest);

    // Keep the remaining evidence valid to isolate each mismatch.
    assert_eq!(a.check(b), Err(Mismatch::Snapshot));
    let mut claim = observe(leaf_a)?;
    claim.snapshot = b.snapshot;
    assert_eq!(claim.check(b), Err(Mismatch::SourceRevision));
    claim.source.digest = b.source.digest;
    assert_eq!(claim.check(b), Err(Mismatch::SourceRevision));

    // Use B's exact snapshot and source while changing one parsed field.
    for syntax in [
        Syntax::Declaration {
            binder: "other".into(),
            binder_span: binder_span.clone(),
            declaration_span: declaration_span.clone(),
        },
        Syntax::Declaration {
            binder: binder.clone(),
            binder_span: binder_span.start + 1..binder_span.end,
            declaration_span: declaration_span.clone(),
        },
        Syntax::Declaration {
            binder: binder.clone(),
            binder_span: binder_span.clone(),
            declaration_span: declaration_span.start + 1..declaration_span.end,
        },
    ] {
        let claim = Observation {
            syntax,
            ..observe(leaf_b)?
        };
        assert_eq!(claim.check(b), Err(Mismatch::Declaration));
    }
    Ok(())
}

#[test]
fn diagnostic_uses_the_same_source_revision_and_range() -> Result<()> {
    let bytes = b"let value =\n";
    let artifact = super::file("invalid.glia", bytes);
    let identity = SnapshotIdentity {
        root: artifact.root,
        descriptor: artifact.root,
        inventory: artifact.root,
        profile: super::PROFILE,
    };
    let evidence = Evidence {
        identity: &identity,
        name: "Invalid",
        signed_path: &artifact.path,
        digest: artifact.sha256,
        bytes,
    };
    let expected = parse_file(std::str::from_utf8(bytes)?).unwrap_err();
    assert_eq!(expected.kind, DiagnosticKind::Syntax);
    let observed = observe(&evidence)?;
    assert_eq!(observed.snapshot, &identity);
    assert_eq!(observed.source.logical_name, "Invalid");
    assert_eq!(observed.source.signed_path, artifact.path);
    assert_eq!(observed.source.digest, artifact.sha256);
    assert_eq!(observed.source.bytes, bytes);
    assert_eq!(
        observed.syntax,
        Syntax::Diagnostic {
            kind: expected.kind,
            span: expected.span,
        }
    );
    Ok(())
}
