//! Checkpoint A. Only this Host harness receives load authority. No input
//! bytes cross the compiler boundary or the spawn request.
#[path = "../codecs/algorithms.rs"]
mod algorithms;
#[path = "../codecs/probes.rs"]
mod codecs;
mod oracle;

use super::{compile, invoke, Pipeline};
use cid::Cid;
use sha2::{Digest, Sha256};
use std::{fs, time::Instant};

const ECHO: &str = include_str!("../conformance/m1/echo-byte.glia");
const IMPORTS: &[&str] = &[
    "wasi:cli/types@0.3.0",
    "wasi:cli/stdin@0.3.0",
    "wasi:cli/stdout@0.3.0",
];

pub(super) async fn test(p: &Pipeline<'_>) {
    let metrics = p.pool.runtime_engine().fuel_metrics();
    let before = metrics.snapshot().oneshot_settled_units;
    let start = Instant::now();
    // Exactly one production compilation. Derive the reference core
    // independently and check the actual embedded bytes before loading.
    let bytes = p.production.build("source", ECHO.as_bytes()).await;
    let elapsed = start.elapsed().as_micros();
    let fuel = metrics.snapshot().oneshot_settled_units - before;
    let cid = Cid::new_v1(
        0x55,
        cid::multihash::Multihash::wrap(0x12, &Sha256::digest(&bytes)).unwrap(),
    );
    let text = compile(ECHO);
    let (core, wrapped) = p.verify_imports(&text, &bytes, IMPORTS).await;
    eprintln!("echo source={} wat={} core={} wrapped={} component={} build_us={elapsed} settled={fuel} cid={cid}",ECHO.len(),text.len(),core.len(),wrapped.len(),bytes.len());
    for (ext, data) in [
        ("glia", ECHO.as_bytes()),
        ("core.wat", text.as_bytes()),
        ("wat", &wrapped),
        ("wasm", &bytes),
    ] {
        fs::write(format!("target/glia/echo-byte.{ext}"), data).unwrap();
    }
    for (case, input) in [("00", &[0][..]), ("ff", &[255][..]), ("eof", &[][..])] {
        let mut load = p.runtime.load_request();
        load.get().init_executable().set_bytecode(&bytes);
        let reply = load.send().promise.await.unwrap();
        let image = cell::executable::loaded_bytecode(&bytes, reply.get().unwrap()).unwrap();
        // invoke awaits the process reply before pipes::transfer opens stdin.
        let (status, out, err) = invoke(&image, None, input, false).await.unwrap();
        assert_eq!((status, out.as_slice(), err.len()), (0, input, 0));
        eprintln!("echo cid={cid} post_spawn={input:02x?} stdout={out:02x?} stderr={err:02x?} exit={status}");
        for (ext, data) in [
            ("stdout", out),
            ("stderr", err),
            ("exit", status.to_string().into_bytes()),
        ] {
            fs::write(format!("target/glia/echo-byte-{case}.{ext}"), data).unwrap();
        }
    }

    // A separate measurement build runs only after execution. It cannot
    // supply command bytes or participate in the production compilation.
    let meter = super::cell::Frontend::new(p.pool, "frontend-meter");
    let sample = meter.run(ECHO.as_bytes()).await;
    assert_eq!(sample.output.unwrap(), text);
    eprintln!("echo replay {}", sample.metrics.trim_end());

    // A discard still reads. No stdout import or writer is necessary.
    let discard = "let main () = let _ = perform IO::read_byte () in ()";
    let reader = p.production.build("source", discard.as_bytes()).await;
    p.verify_imports(&compile(discard), &reader, &IMPORTS[..2])
        .await;
    p.run_command(&reader).await;

    // A different source consumes prefetched bytes and then observes
    // either a terminal error or repeated EOF.
    let action = ECHO.split_once('=').unwrap().1.trim();
    let repeated = format!(
        "let main () = {}{action}",
        format!("let _ = {action} in ").repeat(3)
    );
    let more = p.production.build("source", repeated.as_bytes()).await;
    let more_text = compile(&repeated);
    let (more_core, _) = p.verify_imports(&more_text, &more, IMPORTS).await;
    oracle::test(&p.engine, &core, &more_core, action);
    super::super::stdin::generated(
        &p.pool.runtime_engine(),
        p.driver,
        p.assembler,
        &text,
        &bytes,
        &more,
        &more_text,
    )
    .await;
}
