use glia_frontend::analysis::session::{Rejected, Session};
use glia_frontend::analysis::Failure;
use glia_frontend::source::{
    Digest, Snapshot, SnapshotIdentity, SourceFile, SourceTable, SourceTableLimits,
};
use glia_frontend::types::BindingId;
use glia_frontend::types::{Error, Origin};
use glia_frontend::{parse_phrase, Expression, Phrase};
use sha2::{Digest as _, Sha256};

fn limits() -> SourceTableLimits {
    SourceTableLimits::new(32, 4096, 32768)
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

fn table(snapshot: &Snapshot) -> SourceTable {
    SourceTable::new(
        snapshot
            .evidence_records(limits())
            .unwrap()
            .into_iter()
            .enumerate()
            .map(|(slot, record)| (slot as u32, record)),
        limits(),
    )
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
    let table_a = table(&a);
    let mut session: Session<u32> =
        Session::with_sources(&table_a, a.identity().clone(), limits()).unwrap();
    drop(table_a);
    let mut x_origin = None;
    let mut x_evidence = None;
    let x = publish(&mut session, "let x = 21", 1, |view| {
        let target = view.target.unwrap();
        let (_, origin, _) = view.graph.initializer(target).unwrap();
        assert_eq!(origin.source, 1);
        assert_eq!(view.source_evidence(origin).unwrap().module, "Shell");
        assert_eq!(
            &view.source_evidence(origin).unwrap().bytes[origin.span.clone()],
            b"x"
        );
        x_origin = Some(origin.clone());
        x_evidence = Some(view.evidence_origin(origin).unwrap());
        Ok(())
    })
    .unwrap();
    assert_eq!(x_origin.as_ref().unwrap().span, 4..5);
    assert_eq!(x_evidence.as_ref().unwrap().module, "Shell");
    assert_eq!(x_evidence.as_ref().unwrap().identity, identity("root-a"));

    // An ordinary software upgrade creates B while the existing session keeps A.
    let b = snapshot("root-b");
    let table_b = table(&b);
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
        assert_eq!(
            view.evidence_origin(origin).unwrap().identity,
            identity("root-a")
        );
        Ok(())
    })
    .unwrap();
    assert_ne!(x, y);
    assert_eq!(y_origin.as_ref().unwrap().source, 2);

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

    // A fresh session for B uses B's evidence and cannot resolve A's binding.
    let mut session_b: Session<u32> =
        Session::with_sources(&table_b, b.identity().clone(), limits()).unwrap();
    let mut stale = None;
    let b_id = publish(&mut session_b, "let z = 1", 1, |view| {
        let mut work = 1000;
        stale = Some(view.published(x, &mut work).unwrap().is_none());
        let origin = view.graph.initializer(view.target.unwrap()).unwrap().1;
        assert_eq!(
            view.evidence_origin(origin).unwrap().identity,
            identity("root-b")
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(stale, Some(true));
    assert_ne!(b_id, x);
    assert_eq!(
        session_b
            .evidence_origin(&Origin {
                source: 1,
                span: 0..1
            })
            .unwrap()
            .identity,
        identity("root-b")
    );
    assert_eq!(
        session
            .evidence_origin(&Origin {
                source: 1,
                span: 0..1
            })
            .unwrap()
            .identity,
        identity("root-a")
    );
}

#[test]
fn parse_failures_retain_exact_shell_evidence_and_resource_limits_are_explicit() {
    let a = snapshot("root-parse");
    let table_a = table(&a);
    let strict = SourceTableLimits::new(2, 4096, 32768);
    let mut session: Session<u32> =
        Session::with_sources(&table_a, a.identity().clone(), strict).unwrap();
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
    let evidence = session.source_evidence(&origin).unwrap();
    assert_eq!(evidence.module, "Shell");
    assert_eq!(evidence.bytes, b"let x = ");
    assert_eq!(session.evidence_origin(&origin).unwrap().module, "Shell");

    let mut work = 1 << 20;
    let rejected = session
        .prepare_source::<(), ()>("let y = 1", 2, &mut work, |_, _| Ok(()))
        .err()
        .unwrap();
    assert!(matches!(
        rejected,
        Rejected::Check(Failure::Resource(Error::SchemeLimit | Error::Allocation))
    ));

    // A legacy session rejects registered preparation and vice versa.
    let mut legacy: Session<u32> = Session::default();
    let mut work = 1000;
    assert!(matches!(
        legacy
            .prepare_source::<(), ()>("let y = 1", 1, &mut work, |_, _| unreachable!())
            .err(),
        Some(Rejected::Check(Failure::InvalidHandle))
    ));
    let registered_snapshot = snapshot("root-legacy-check");
    let registered_table = table(&registered_snapshot);
    let mut registered: Session<u32> = Session::with_sources(
        &registered_table,
        registered_snapshot.identity().clone(),
        limits(),
    )
    .unwrap();
    let parsed = parse_phrase("let x = 1").unwrap();
    let mut work = 1000;
    assert!(matches!(
        registered
            .prepare::<(), ()>(&parsed, 1, &mut work, |_, _| unreachable!())
            .err(),
        Some(Rejected::Check(Failure::InvalidHandle))
    ));
}

#[test]
fn session_rejects_mismatched_snapshot_identity_for_retained_records() {
    let a = snapshot("root-session-a");
    let table = table(&a);
    let mismatch = Session::<u32>::with_sources(&table, identity("root-session-b"), limits());
    assert!(matches!(mismatch, Err(Failure::InvalidHandle)));
}
