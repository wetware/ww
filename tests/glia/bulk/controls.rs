use super::super::{build, Inject, Outcome};
use super::{control, executor, RuntimeEngine, ALEMBIC};

async fn check(
    engine: &RuntimeEngine,
    bytes: &[u8],
    mode: Inject,
    expected: Outcome,
    output: &[u8],
    attempts: usize,
) {
    let observed = super::super::check(engine.clone(), bytes, expected, mode).await;
    assert_eq!(observed.bytes, output, "{mode:?}");
    assert_eq!(observed.attempts, attempts, "{mode:?}");
}

pub(super) async fn test(
    engine: RuntimeEngine,
    driver: &executor::Client,
    assembler: &executor::Client,
) {
    use Inject::*;
    use Outcome::*;
    let compile = async |source: String| build(driver, assembler, "core", &source).await.unwrap();
    let send = "i32.const 16 i32.const 6 call $send";
    let command = compile(control(send)).await;
    for (mode, outcome, len, attempts) in [
        (Short, Unit, 6, 3),
        (FailSuffix, Failure, 2, 2),
        (BlockSuffix, Cancelled, 2, 1),
        (Flush, Failure, 6, 1),
        (BlockFlush, Cancelled, 6, 1),
    ] {
        check(&engine, &command, mode, outcome, &ALEMBIC[..len], attempts).await;
    }

    // The second write is explicit and runs only after catching tag 1.
    let catch = compile(control(&format!(
        "{send} i32.const 1 i32.ne if unreachable end
         i32.const 21 i32.const 1 call $send"
    )))
    .await;
    check(&engine, &catch, FailSuffix, Unit, &[0xe2, 0x9a, 0x8f], 3).await;

    let byte = compile(control(
        "i32.const 16 i32.const 1 call $send i32.const 1 i32.ne",
    ))
    .await;
    check(&engine, &byte, Flush, Unit, &ALEMBIC[..1], 1).await;

    // A short AsyncWrite can be absorbed by the host. Also limit the actual
    // canonical write to two bytes while leaving the adapter's offer at six.
    let wat = String::from_utf8(
        build(driver, assembler, "wrap", &control(send))
            .await
            .unwrap(),
    )
    .unwrap();
    let short = wat.replace("local.get $chunk call $write", "i32.const 2 call $write");
    let bytes = build(driver, assembler, "assemble", &super::counted(&short, 1, 3))
        .await
        .unwrap();
    check(&engine, &bytes, Accept, Unit, ALEMBIC, 3).await;

    // Isolate zero progress and excessive progress with successful completion,
    // then full transfer with failed completion.
    let transfer = "local.get $writer call $complete";
    assert_eq!(wat.matches(transfer).count(), 1);
    for (status, mode) in [(0, Accept), (7 << 4, Accept), (6 << 4, Flush)] {
        let bytes = build(
            driver,
            assembler,
            "assemble",
            &wat.replace(transfer, &format!("{transfer} drop i32.const {status}")),
        )
        .await
        .unwrap();
        check(&engine, &bytes, mode, Failure, ALEMBIC, 1).await;
    }

    let ordered = compile(control(
        "i32.const 16 i32.const 1 call $send if unreachable end
         i32.const 65536 i32.const 0 call $send if unreachable end
         i32.const 17 i32.const 5 call $send",
    ))
    .await;
    check(&engine, &ordered, Accept, Unit, ALEMBIC, 2).await;
    for (ptr, len) in [(0, 0), (15, 1), (65535, 2), (65537, 0), (-1, 2), (16, -1)] {
        let bytes = compile(control(&format!(
            "i32.const {ptr} i32.const {len} call $send"
        )))
        .await;
        check(&engine, &bytes, Accept, Fault, &[], 0).await;
    }
}
