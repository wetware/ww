use glia_frontend::analysis::session::{Rejected, Session};
use glia_frontend::analysis::Failure;
use glia_frontend::parse_phrase;
use glia_frontend::source::{
    Digest, NonModuleKind, RegisteredSource, Snapshot, SnapshotIdentity, SourceFile, SourceOrigin,
    SourceRegistrationLimits,
};
use glia_frontend::types::{BindingId, Error, Origin};
use glia_frontend::{Expression, Phrase};
use sha2::{Digest as _, Sha256};

fn limits() -> SourceRegistrationLimits {
    SourceRegistrationLimits::new(32, 4096, 32768, 256)
}

fn identity(root: &str) -> SnapshotIdentity {
    SnapshotIdentity {
        root: root.into(),
        descriptor: format!("descriptor-{root}"),
        inventory: format!("inventory-{root}"),
        profile: "synthetic-v1".into(),
    }
}

fn snapshot(root: &str) -> Snapshot {
    let bytes = b"let value = 1\n";
    Snapshot::new(
        identity(root),
        "Prelude",
        vec![(
            "Prelude".into(),
            vec![SourceFile::new(
                "lib/prelude.glia",
                Digest::sha256(Sha256::digest(bytes).into()),
                bytes.to_vec(),
            )],
        )],
    )
    .unwrap()
}

fn retained_snapshot_identity(session: &Session<u32>) -> SnapshotIdentity {
    session
        .registry()
        .unwrap()
        .iter()
        .find_map(|(_, source)| match source {
            RegisteredSource::Snapshot(record) => Some(record.identity().clone()),
            RegisteredSource::NonModule(_) => None,
        })
        .unwrap()
}

fn publish(
    session: &mut Session<u32>,
    source: &str,
    revision: u32,
    observe: impl FnOnce(&glia_frontend::analysis::session::Checked<'_, u32>) -> Result<(), ()>,
) -> Result<BindingId, ()> {
    let mut work = 1 << 20;
    let prepared = session
        .prepare_source(source, revision, &mut work, |view, _| {
            observe(view)?;
            Ok::<_, ()>(())
        })
        .map_err(|rejected| match rejected {
            Rejected::Check(_) | Rejected::Admission(()) => (),
        })?;
    let (_, evaluation) = prepared.begin_evaluation();
    evaluation.publish(revision).map_err(|_| ())
}

#[test]
fn retained_snapshot_evidence_survives_upgrade_and_new_expressions() {
    let a = snapshot("root-a");
    let mut session: Session<u32> = Session::with_snapshot(&a, &[], limits()).unwrap();
    drop(a);
    let mut x_origin = None;
    let mut x_evidence = None;
    let x = publish(&mut session, "let x = 21", 1, |view| {
        let target = view.target.unwrap();
        let (_, origin, _) = view.graph.initializer(target).unwrap();
        assert_eq!(origin.source, 1);
        let source = view.source_origin(origin).unwrap();
        let SourceOrigin::NonModule(evidence) = &source else {
            panic!("expected non-module entry evidence")
        };
        assert_eq!(evidence.kind, NonModuleKind::Entry);
        assert_eq!(evidence.key, "shell/0000000000");
        assert_eq!(evidence.length, "let x = 21".len());
        assert_eq!(
            &view.registered_source(origin).unwrap().bytes()[origin.span.clone()],
            b"x"
        );
        x_origin = Some(origin.clone());
        x_evidence = Some(source);
        Ok(())
    })
    .unwrap();
    assert_eq!(x_origin.as_ref().unwrap().span, 4..5);
    assert_eq!(retained_snapshot_identity(&session), identity("root-a"));

    // A separate upgraded snapshot uses a separate session; this session
    // keeps A for new expressions.
    let b = snapshot("root-b");
    let mut session_b: Session<u32> = Session::with_snapshot(&b, &[], limits()).unwrap();
    let mut y_origin = None;
    let y = publish(&mut session, "let y = x", 2, |view| {
        let Phrase::Definition(def) = view.parsed.root() else {
            panic!()
        };
        let fact = view.fact(def.body).unwrap();
        let instance = view.graph.instance(fact.reference.unwrap()).unwrap();
        assert_eq!(instance.binding, x);
        let mut work = 1000;
        let published = view.published(x, &mut work).unwrap().unwrap();
        assert_eq!(published.name, "x");
        assert_eq!(*published.value, 1);
        assert_eq!(published.origin, x_origin.as_ref());
        assert_eq!(published.evidence, x_evidence.as_ref());
        let origin = view.graph.initializer(view.target.unwrap()).unwrap().1;
        assert_eq!(origin.source, 2);
        y_origin = Some(origin.clone());
        assert!(matches!(
            view.source_origin(origin).unwrap(),
            SourceOrigin::NonModule(_)
        ));
        Ok(())
    })
    .unwrap();
    assert_ne!(x, y);
    assert_eq!(y_origin.as_ref().unwrap().source, 2);
    assert_eq!(retained_snapshot_identity(&session), identity("root-a"));

    // A new expression after the upgrade still uses the retained A snapshot.
    let mut work = 1 << 20;
    let prepared = session
        .prepare_source("x", 3, &mut work, |view, _| {
            let Phrase::Expression(expr) = view.parsed.root() else {
                panic!()
            };
            match expr.kind() {
                Expression::Name(_) => {}
                _ => panic!(),
            }
            let fact = view.fact(expr).unwrap();
            let instance = view.graph.instance(fact.reference.unwrap()).unwrap();
            assert_eq!(instance.binding, x);
            assert!(view.target.is_none());
            Ok::<_, ()>(())
        })
        .unwrap();
    let (_, evaluation) = prepared.begin_evaluation();
    assert_eq!(evaluation.publish(3), Err(3));

    let mut stale = None;
    let b_id = publish(&mut session_b, "let z = 1", 1, |view| {
        let mut work = 1000;
        stale = Some(view.published(x, &mut work).unwrap().is_none());
        let origin = view.graph.initializer(view.target.unwrap()).unwrap().1;
        assert!(matches!(
            view.source_origin(origin).unwrap(),
            SourceOrigin::NonModule(_)
        ));
        Ok(())
    })
    .unwrap();
    assert_eq!(stale, Some(true));
    assert_ne!(b_id, x);
    assert_eq!(retained_snapshot_identity(&session_b), identity("root-b"));
    assert_eq!(retained_snapshot_identity(&session), identity("root-a"));
}

#[test]
fn parse_failures_retain_exact_shell_evidence_and_resource_limits_are_explicit() {
    let a = snapshot("root-parse");
    let strict = SourceRegistrationLimits::new(2, 4096, 32768, 256);
    let mut session: Session<u32> = Session::with_snapshot(&a, &[], strict).unwrap();
    let mut work = 1 << 20;
    let failure = session
        .prepare_source::<(), ()>("let x = ", 1, &mut work, |_, _| unreachable!())
        .err()
        .unwrap();
    let Rejected::Check(Failure::Parse {
        revision,
        diagnostic,
    }) = failure
    else {
        panic!("expected parse failure")
    };
    assert_eq!(revision, 1);
    assert_eq!(diagnostic.span, 8..8);
    let origin = Origin {
        source: revision,
        span: diagnostic.span.clone(),
    };
    let source = session.registered_source(&origin).unwrap();
    assert_eq!(source.bytes(), b"let x = ");
    let SourceOrigin::NonModule(evidence) = session.source_origin(&origin).unwrap() else {
        panic!("expected non-module evidence")
    };
    assert_eq!(evidence.kind, NonModuleKind::Entry);
    assert_eq!(evidence.key, "shell/0000000000");
    assert!(session.source_evidence(&origin).is_none());

    // Snapshot evidence remains exactly resolvable too.
    let snapshot_origin = Origin {
        source: 0,
        span: 0..3,
    };
    assert_eq!(
        session.evidence_origin(&snapshot_origin).unwrap().module,
        "Prelude"
    );

    let mut work = 1 << 20;
    let rejected = session
        .prepare_source::<(), ()>("let y = 1", 2, &mut work, |_, _| Ok(()))
        .err()
        .unwrap();
    assert!(matches!(
        rejected,
        Rejected::Check(Failure::Resource(Error::SchemeLimit | Error::Allocation))
    ));

    // Legacy and registered session preparation stay separate.
    let mut legacy: Session<u32> = Session::default();
    let mut work = 1000;
    assert!(matches!(
        legacy
            .prepare_source::<(), ()>("let y = 1", 1, &mut work, |_, _| unreachable!())
            .err(),
        Some(Rejected::Check(Failure::InvalidHandle))
    ));
    let registered_snapshot = snapshot("root-legacy-check");
    let mut registered: Session<u32> =
        Session::with_snapshot(&registered_snapshot, &[], limits()).unwrap();
    let parsed = parse_phrase("let x = 1").unwrap();
    let mut work = 1000;
    assert!(matches!(
        registered
            .prepare::<(), ()>(&parsed, 1, &mut work, |_, _| unreachable!())
            .err(),
        Some(Rejected::Check(Failure::InvalidHandle))
    ));
}
