//! Test grants for the real command driver. The Host alone loads images.
//! A fixed epoch exercises the delegated method profile, not admission,
//! retirement, private supervision or final artifact acceptance.
use super::{invoke, load, pipes, ticked_executor::TickedExecutor};
use authority::{Epoch, EpochGuard, GraftBuilder, MembraneServer};
use membrane::{membrane_with_guarded_handoff, Allowlist, GuardedPolicy, MethodProfile, Policy};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};
use ww::system_capnp::{byte_stream, executor, membrane as grants, process, runtime};

const FRONT: &str = "glia.frontend";
const ASM: &str = "glia.assembler";
const SOURCE: &[&str] = &[FRONT, ASM];
const WAT: &[&str] = &[ASM];

#[derive(Default)]
struct Trace {
    children: RefCell<Vec<grants::Client>>,
    launches: RefCell<Vec<&'static str>>,
    streams: Cell<usize>,
    grafts: Cell<usize>,
}

struct Allowed {
    methods: Allowlist,
    streams: Allowlist,
    trace: Rc<Trace>,
}

impl Policy for Allowed {
    fn check(&self, interface: u64, method: u16) -> capnp::Result<()> {
        self.methods.check(interface, method)?;
        if self.streams.check(interface, method).is_ok() {
            self.trace.streams.set(self.trace.streams.get() + 1);
        }
        Ok(())
    }
}

fn policy(trace: Rc<Trace>, guard: EpochGuard) -> anyhow::Result<Rc<dyn Policy>> {
    let spawn = MethodProfile::new().allow_method(executor::Client::spawn_request)?;
    let pipes = MethodProfile::new()
        .allow_method(process::Client::stdin_request)?
        .allow_method(process::Client::stdout_request)?
        .allow_method(process::Client::stderr_request)?
        .allow_method(process::Client::wait_request)?;
    let streams = MethodProfile::new()
        .allow_method(byte_stream::Client::read_request)?
        .allow_method(byte_stream::Client::write_request)?
        .allow_method(byte_stream::Client::close_request)?;
    let methods = [
        spawn.method_keys(),
        pipes.method_keys(),
        streams.method_keys(),
    ]
    .into_iter()
    .flatten()
    .fold(Allowlist::new(), |list, k| {
        list.allow(k.interface_id, k.method_id)
    });
    let allowed = Allowed {
        methods,
        streams: streams.build(),
        trace,
    };
    Ok(Rc::new(
        GuardedPolicy::new(Box::new(allowed)).with_guard(Rc::new(guard)),
    ))
}

struct Stage {
    tool: executor::Client,
    role: &'static str,
    fault: Option<&'static str>,
    trace: Rc<Trace>,
}

impl executor::Server for Stage {
    async fn spawn(
        self: Rc<Self>,
        params: executor::SpawnParams,
        mut results: executor::SpawnResults,
    ) -> capnp::Result<()> {
        let p = params.get()?;
        assert!(p.get_pipe_stderr());
        assert_eq!(p.get_env()?.len(), 0);
        assert_eq!(p.get_args()?.len(), 1);
        assert_eq!(
            p.get_args()?.get(0)?.to_str()?,
            self.role.strip_prefix("glia.").unwrap()
        );
        let child = p.get_membrane()?;
        self.trace.launches.borrow_mut().push(self.role);
        for _ in 0..2 {
            let reply = child.graft_request().send().promise.await?;
            let g = reply.get()?;
            assert!(!g.get_peer_id()?.is_empty());
            assert!(!g.has_runtime() && !g.has_stat() && !g.has_identity() && !g.has_authority());
            assert!(!g.has_network() && !g.has_routing());
            assert_eq!(g.get_extras()?.len(), 0);
        }
        self.trace.children.borrow_mut().push(child);
        let mut request = self.tool.spawn_request();
        request.set(p)?;
        if let Some(mode) = self.fault {
            // Only the Host substitutes a failing fixture.
            let mut args = request.get().init_args(2);
            args.set(0, "tool");
            args.set(1, mode);
        }
        let proc = request.send().promise.await?.get()?.get_process()?;
        results.get().set_process(proc);
        Ok(())
    }
}

struct Graft {
    trace: Rc<Trace>,
    tools: Vec<(&'static str, executor::Client)>,
}

impl GraftBuilder for Graft {
    fn build(
        &self,
        _: &EpochGuard,
        mut g: grants::graft_results::Builder<'_>,
    ) -> capnp::Result<()> {
        self.trace.grafts.set(self.trace.grafts.get() + 1);
        g.set_peer_id(b"glia-test");
        // Construct the wire list directly to exercise duplicate names too.
        let mut extras = g.init_extras(self.tools.len() as u32);
        for (i, (name, tool)) in self.tools.iter().enumerate() {
            let mut extra = extras.reborrow().get(i as u32);
            extra.set_name(*name);
            extra.init_cap().set_as_capability(tool.client.clone().hook);
        }
        Ok(())
    }
}

pub(crate) struct Driver {
    image: executor::Client,
    frontend: executor::Client,
    assembler: executor::Client,
}

struct Run {
    code: i32,
    bytes: Vec<u8>,
    diagnostic: String,
    streams: usize,
}

impl Run {
    fn reject(self, expected: &str) -> String {
        assert_ne!(self.code, 0, "{expected}");
        assert!(self.bytes.is_empty());
        assert!(
            self.diagnostic.contains(expected),
            "expected {expected}: {}",
            self.diagnostic
        );
        if self.diagnostic.len() <= 256 {
            eprintln!(
                "driver rejected status={} artifact_bytes=0 diagnostic={:?}",
                self.code, self.diagnostic
            );
        }
        self.diagnostic
    }
}

// Finite lifetime per process for terminal fuel accounting. Only the Host
// derives Executors. The driver cannot derive, inspect or load an image.
async fn bounded(image: &executor::Client) -> executor::Client {
    let mut request = image.with_limits_request();
    request
        .get()
        .init_limits()
        .init_wasm()
        .init_lifetime()
        .set_restrict_to(10_000_000_000);
    request
        .send()
        .promise
        .await
        .unwrap()
        .get()
        .unwrap()
        .get_executor()
        .unwrap()
}

impl Driver {
    pub(crate) async fn new(runtime: &runtime::Client, assembler: &executor::Client) -> Self {
        Self {
            image: bounded(&load(runtime, "command-driver").await.unwrap()).await,
            frontend: bounded(&load(runtime, "frontend").await.unwrap()).await,
            assembler: bounded(assembler).await,
        }
    }

    async fn run(
        &self,
        mode: &str,
        input: &[u8],
        roles: &[&'static str],
        expected: &[&str],
        fault: Option<(&str, &executor::Client, &'static str)>,
        close: bool,
    ) -> Run {
        let guard = EpochGuard::fixed(Epoch::zero());
        let trace = Rc::new(Trace::default());
        let policy = policy(trace.clone(), guard.clone()).unwrap();
        let tools = roles
            .iter()
            .rev()
            .map(|&role| {
                let (tool, fault) = match fault {
                    Some((target, tool, mode)) if role == target => (tool, Some(mode)),
                    _ if role == FRONT => (&self.frontend, None),
                    _ => (&self.assembler, None),
                };
                let stage: executor::Client = capnp_rpc::new_client(Stage {
                    tool: tool.clone(),
                    role,
                    fault,
                    trace: trace.clone(),
                });
                (role, membrane_with_guarded_handoff(stage, policy.clone()))
            })
            .collect();
        let graft = Graft {
            tools,
            trace: trace.clone(),
        };
        let mut spawn = self.image.spawn_request();
        spawn
            .get()
            .set_membrane(capnp_rpc::new_client(MembraneServer::new(
                guard.receiver,
                graft,
            )));
        spawn.get().set_pipe_stderr(true);
        let mut args = spawn.get().init_args(2);
        args.set(0, "command-driver");
        args.set(1, mode);
        let (code, bytes, stderr) = tokio::time::timeout(Duration::from_secs(120), async {
            let proc = spawn.send().promise.await?.get()?.get_process()?;
            pipes::transfer(proc, input, close).await
        })
        .await
        .unwrap()
        .unwrap();
        let diagnostic = String::from_utf8(stderr).unwrap();
        assert_eq!(
            trace.grafts.get(),
            usize::from(matches!(mode, "source" | "wat")),
            "{diagnostic}"
        );
        assert_eq!(&*trace.launches.borrow(), expected, "{diagnostic}");
        let children = trace.children.borrow();
        assert_eq!(children.len(), expected.len());
        if let [a, b] = children.as_slice() {
            assert_ne!(a.client.hook.get_ptr(), b.client.hook.get_ptr());
        }
        Run {
            code,
            bytes,
            diagnostic,
            streams: trace.streams.get(),
        }
    }

    async fn success(&self, mode: &str, input: &[u8]) -> Run {
        let roles = if mode == "source" { SOURCE } else { WAT };
        let run = self.run(mode, input, roles, roles, None, false).await;
        assert_eq!(run.code, 0, "{mode}: {}", run.diagnostic);
        assert!(!run.bytes.is_empty() && run.streams > 0);
        run
    }

    pub(crate) async fn build(&self, mode: &str, input: &[u8]) -> Vec<u8> {
        let run = self.success(mode, input).await;
        assert!(run.diagnostic.is_empty(), "{}", run.diagnostic);
        run.bytes
    }

    pub(crate) async fn reject(&self, mode: &str, input: &[u8], expected: &str) {
        // The case describes the expected point of rejection. The driver
        // receives the same argv for both WAT cases.
        let (mode, roles, stages) = match mode {
            "source" => ("source", SOURCE, &[FRONT][..]),
            "core" => ("wat", WAT, &[][..]),
            "component" => ("wat", WAT, WAT),
            _ => unreachable!(),
        };
        self.run(mode, input, roles, stages, None, false)
            .await
            .reject(expected);
    }

    async fn wat_controls(&self, fixture: &executor::Client) {
        let field = r#"(func (export "glia_main_v2") (result i32) i32.const 0)"#;
        let module = format!("(module {field})");
        let binary = self.build("wat", module.as_bytes()).await;
        let prefix = " ;; (component fake)\n (; nested (; ) ;) ;)\t";
        assert_eq!(
            self.build("wat", format!("{prefix}{module}").as_bytes())
                .await,
            binary
        );
        assert_eq!(self.build("wat", field.as_bytes()).await, binary);

        let component = include_str!("../fixtures/counted-start-component.wat").replacen(
            "(component",
            "( (; head ;) component",
            1,
        );
        let text = format!(r#"{prefix}(@unknown (x "(")) {component} ;; end"#);
        let bytes = text.as_bytes();
        let actual = self.build("wat", bytes).await;
        assert_eq!(actual, wat::parse_str(&text).unwrap());
        // The copy fixture records exactly what crossed the assembler pipe.
        let copy = self
            .run("wat", bytes, WAT, WAT, Some((ASM, fixture, "copy")), false)
            .await;
        assert_eq!(copy.code, 0);
        assert_eq!(copy.bytes, bytes);
        // Even a well-formed component cannot bypass the core ABI check
        // when a substitute frontend sends it in source mode.
        self.run(
            "source",
            bytes,
            SOURCE,
            &[FRONT],
            Some((FRONT, fixture, "copy")),
            false,
        )
        .await
        .reject("builder:");

        let long = format!("(component (bad {}))", "x".repeat(32 * 1024));
        for (input, launches, reason) in [
            (&b""[..], &[][..], "builder:"),
            (b"(; (; ;)", &[], "builder:"),
            (b"(@unknown (foo)", &[], "builder:"),
            (b"(componentx)", &[], "builder:"),
            (b"(module (func", &[], "builder:"),
            (b"\xff", &[], "utf-8"),
            (b"(component", WAT, "assembler: WAT"),
            (b"(component) (component)", WAT, "assembler: WAT"),
            (long.as_bytes(), WAT, "[truncated]"),
        ] {
            let reject = || self.run("wat", input, WAT, launches, None, false);
            let first = reject().await.reject(reason);
            assert!(first.len() < 17 * 1024);
            assert_eq!(first, reject().await.reject(reason));
        }
    }

    pub(crate) async fn controls(&self, runtime: &runtime::Client) {
        use glia_frontend::{command::STAGE_LIMIT, SOURCE_BYTES};
        for (mode, roles, reason) in [
            ("unknown", WAT, "expected source"),
            ("source", WAT, "unexpected driver grants"),
            ("source", &[ASM, ASM], "glia.frontend"),
            ("source", &[FRONT, FRONT], "glia.assembler"),
            ("core", WAT, "expected source or wat"),
            ("component", WAT, "expected source or wat"),
            ("wat", SOURCE, "unexpected driver grants"),
            ("wat", &[FRONT], "glia.assembler"),
            ("wat", &[], "unexpected driver grants"),
        ] {
            self.run(mode, b"", roles, &[], None, false)
                .await
                .reject(reason);
        }

        for (mode, limit, roles) in [("source", SOURCE_BYTES, SOURCE), ("wat", STAGE_LIMIT, WAT)] {
            self.run(mode, &vec![b' '; limit + 1], roles, &[], None, false)
                .await
                .reject("input: Limit");
        }
        let src = include_bytes!("conformance/m1/unit-main.glia");
        let binary = self.build("source", src).await;
        let mut padded = src.to_vec();
        padded.resize(SOURCE_BYTES, b' ');
        assert_eq!(self.build("source", &padded).await, binary);
        self.reject("core", b"(module)", "missing glia_main_v2")
            .await;
        self.reject("component", b"(component", "assembler: WAT")
            .await;
        self.reject("component", b"(component)", "expected wasi:cli/run")
            .await;
        self.reject(
            "component",
            br#"(component (import "other:tool/cap" (instance)))"#,
            "disallowed import",
        )
        .await;
        self.reject(
            "source",
            b"let main () = bad",
            "frontend revision 1 check Unresolved",
        )
        .await;
        self.reject(
            "source",
            b"let main () =",
            "frontend revision 1 parse Syntax",
        )
        .await;
        self.reject(
            "source",
            include_bytes!("../../glia/frontend/tests/fixtures/specialize/computed-callback.glia"),
            "specialization Unsupported",
        )
        .await;

        let fixture = load(runtime, "tool").await.unwrap();
        self.wat_controls(&fixture).await;
        // Binary bytes cannot enter the text route. Exercise a complete
        // binary followed by failure directly through the same stage runner.
        let probe = load(runtime, "driver").await.unwrap();
        let (status, out, err) = invoke(&probe, Some((&fixture, "fail")), &binary, false)
            .await
            .unwrap();
        assert_ne!(status, 0);
        assert!(out.is_empty() && String::from_utf8(err).unwrap().contains("Exit(1)"));

        // An unsuccessful frontend must not reach assembly. An unsuccessful
        // assembler must not publish even its complete copied input.
        let (code, core, err) = invoke(&self.frontend, None, src, false).await.unwrap();
        assert_eq!(code, 0);
        assert!(err.is_empty());
        for (role, mode, input, failure) in [
            (FRONT, "copy", &[][..], "frontend stage: empty output"),
            (FRONT, "fail", &core[..], "Exit(1)"),
            (ASM, "fail", &b"(component)"[..], "Exit(1)"),
            (FRONT, "early", &padded[..], "Transport"),
            (
                FRONT,
                "reject",
                &padded[..],
                "rejected before reading stdin",
            ),
            (FRONT, "overflow", &[][..], "OutputTooLarge"),
            (FRONT, "stderr-overflow", &[][..], "DiagnosticsTooLarge"),
        ] {
            let (route, roles) = if role == ASM {
                ("wat", WAT)
            } else {
                ("source", SOURCE)
            };
            let message = self
                .run(
                    route,
                    input,
                    roles,
                    &[role],
                    Some((role, &fixture, mode)),
                    false,
                )
                .await
                .reject(failure);
            assert!(message.len() < 17 * 1024);
            if mode == "fail" {
                assert!(message.starts_with("fixture diagnostic\n"));
                assert!(message[16 * 1024..].starts_with("[truncated]\n"));
            }
        }
        self.run("source", src, SOURCE, SOURCE, None, true)
            .await
            .reject("final output transfer");
        assert_eq!(self.build("source", src).await, binary);

        // Independent Host authorization. No compile stage has the loader.
        let mut load = runtime.load_request();
        load.get().init_executable().set_bytecode(&binary);
        let reply = load.send().promise.await.unwrap();
        let command = cell::executable::loaded_bytecode(&binary, reply.get().unwrap()).unwrap();
        for _ in 0..2 {
            assert_eq!(
                invoke(&command, None, &[], false).await.unwrap(),
                (0, vec![], vec![])
            );
        }
    }

    pub(crate) async fn meter(runtime: &runtime::Client) -> Self {
        Self {
            image: bounded(&load(runtime, "command-driver-meter").await.unwrap()).await,
            frontend: bounded(&load(runtime, "frontend-meter").await.unwrap()).await,
            assembler: bounded(&load(runtime, "assembler-meter").await.unwrap()).await,
        }
    }

    // Isolate each production run on this Host. Include delegation and
    // transfers through driver exit. Exclude loading and oracle execution.
    pub(crate) async fn measure(
        &self,
        pool: &TickedExecutor,
        meter: &Self,
        case: &str,
        [source, core, wrapped, binary]: [&[u8]; 4],
    ) {
        let metrics = pool.runtime_engine().fuel_metrics();
        for (mode, route, input) in [
            ("source", "source", source),
            ("core", "wat", core),
            ("component", "wat", wrapped),
        ] {
            for i in 0..=10 {
                let before = metrics.snapshot().oneshot_settled_units;
                let start = Instant::now();
                let run = self.success(route, input).await;
                let us = start.elapsed().as_micros();
                let fuel = metrics.snapshot().oneshot_settled_units - before;
                assert_eq!(run.bytes, binary);
                assert!(run.diagnostic.is_empty());
                assert!(fuel > 0);
                eprintln!("driver,{case},{mode},{i},{us},{fuel},{}", run.streams);
            }
            // One separate replay for requested allocations and stage spans.
            let run = meter.success(route, input).await;
            assert_eq!(run.bytes, binary);
            let mut rows = run.diagnostic.lines();
            if mode == "source" {
                assert!(rows.next().unwrap().starts_with("meter,"));
                assert!(rows.next().unwrap().starts_with(&format!(
                    "stage,frontend,{},{},",
                    source.len(),
                    core.len()
                )));
            }
            assert!(rows.next().unwrap().starts_with("heap,assembler,"));
            assert!(rows.next().unwrap().starts_with(&format!(
                "stage,assembler,{},{},",
                wrapped.len(),
                binary.len()
            )));
            assert!(rows.next().unwrap().starts_with("heap,driver,"));
            assert!(rows.next().is_none());
            for row in run.diagnostic.lines() {
                if let Some(fields) = row.strip_prefix("heap,") {
                    let stats: Vec<u64> = fields
                        .split(',')
                        .skip(1)
                        .map(|s| s.parse().unwrap())
                        .collect();
                    let [pages, peak, cumulative, _, _] = stats[..] else {
                        panic!("{row}")
                    };
                    assert!((1..=2048).contains(&pages));
                    assert!(0 < peak && peak <= cumulative && peak <= pages * 65536);
                }
                eprintln!("replay,{case},{mode},{row}");
            }
        }
    }
}
