use super::supervision::Cleanup;
use super::*;
use authority::Epoch;
use membrane::{
    call_failure_code,
    CallFailureCode::{self, PermissionDenied, StaleEpoch},
};
use tokio::sync::watch;

const COMPONENT: &[u8] = include_bytes!("../fixtures/counted-start-component.wat");
const CORE: &[u8] = include_bytes!("abi/alembic.wat");

impl Trace {
    pub(super) async fn exits(&self) -> Result<Vec<i32>> {
        let observations = self.observations.borrow().clone();
        let mut exits = Vec::new();
        for observation in observations {
            let Cleanup::Confirmed(code) = observation.cleanup().await else {
                anyhow::bail!("unconfirmed cleanup")
            };
            exits.push(code);
        }
        Ok(exits)
    }
}

fn denied<T>(result: capnp::Result<T>, code: CallFailureCode) {
    let error = result.err().expect("allowed restricted call");
    assert_eq!(call_failure_code(&error), Some(code), "{error}");
}

impl Admitted<'_> {
    pub(in crate::glia_installation) async fn qualify(
        &self,
        mode: Mode,
        images: &[(Role, Cid)],
    ) -> Result<()> {
        assert_eq!(self.grant.mode, mode);
        let trace = Rc::new(Trace::default());
        let input = if mode == Mode::CoreWat {
            CORE
        } else {
            COMPONENT
        };
        let (status, bytes, err) = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            self.invoke(&trace, input, false),
        )
        .await??;
        assert_eq!(status, 0, "{mode:?}: {}", String::from_utf8_lossy(&err));
        assert!(err.is_empty());
        // Observe the transport result only. Never load or execute it.
        assert!(bytes.starts_with(b"\0asm\x0d\0\x01\0"));
        if mode != Mode::CoreWat {
            assert_eq!(bytes, wat::parse_bytes(COMPONENT)?.as_ref());
        }
        let expected: Vec<_> = images
            .iter()
            .copied()
            .filter(|(role, _)| mode == Mode::Source || *role != Role::Frontend)
            .collect();
        assert_eq!(*trace.launches.borrow(), expected);
        assert_eq!(trace.grafts.get(), 1);
        assert_eq!(trace.exits().await?, vec![0; expected.len()]);
        let children = trace.children.borrow();
        assert_eq!(children.len(), expected.len() - 1);
        if let [a, b] = children.as_slice() {
            assert_ne!(a.client.hook.get_ptr(), b.client.hook.get_ptr());
        }
        Ok(())
    }

    pub(in crate::glia_installation) async fn denied_before_dispatch(
        &self,
        retire: Option<Box<dyn FnOnce()>>,
    ) -> Result<()> {
        let trace = Rc::new(Trace::default());
        let already_stale = retire.is_none();
        trace.before_driver.set(retire);
        let error = self.invoke(&trace, COMPONENT, false).await.unwrap_err();
        assert!(trace.before_driver.take().is_none());
        assert_eq!(trace.prepared.get(), !already_stale);
        assert!(error.to_string().contains("stale") || error.to_string().contains("closed"));
        assert!(trace.launches.borrow().is_empty());
        assert_eq!(trace.grafts.get(), 0);
        Ok(())
    }

    pub(in crate::glia_installation) async fn retire_at_graft(
        &self,
        tx: &watch::Sender<Epoch>,
    ) -> Result<()> {
        let trace = Rc::new(Trace::default());
        let tx = tx.clone();
        trace
            .before_graft
            .set(Some(Box::new(move || tx.send_modify(|e| e.seq += 1))));
        let result = self.invoke(&trace, b"", false).await;
        // The guest may request its graft before spawn returns to the Host.
        // In that order the Host must also suppress the driver handoff.
        let observation = trace.observations.borrow()[0].clone();
        let Cleanup::Confirmed(status) = observation.cleanup().await else {
            anyhow::bail!("unconfirmed driver cleanup");
        };
        assert_ne!(status, 0);
        if observation.handed_off.get() {
            let (exit, out, _) = result?;
            assert_eq!(exit, status);
            assert!(out.is_empty());
        } else {
            denied(
                result.map_err(|e| e.downcast::<capnp::Error>().unwrap()),
                StaleEpoch,
            );
            assert!(observation.termination_requested.get());
        }
        assert!(trace.before_graft.take().is_none());
        assert_eq!(trace.grafts.get(), 0);
        assert_eq!(trace.launches.borrow().len(), 1);
        assert_eq!(trace.exits().await?, [status]);
        Ok(())
    }

    pub(in crate::glia_installation) async fn retire_at_tool(
        &self,
        tx: &watch::Sender<Epoch>,
    ) -> Result<()> {
        let trace = Rc::new(Trace::default());
        let tx = tx.clone();
        trace
            .before_tool
            .set(Some(Box::new(move || tx.send_modify(|e| e.root = None))));
        let (status, out, _) = self.invoke(&trace, CORE, false).await?;
        assert_ne!(status, 0);
        assert!(out.is_empty());
        assert!(trace.before_tool.take().is_none());
        assert_eq!(trace.grafts.get(), 1);
        assert_eq!(trace.launches.borrow().len(), 1);
        assert_eq!(trace.exits().await?, [status]);
        Ok(())
    }

    pub(in crate::glia_installation) async fn stage_failures(&self) -> Result<()> {
        for (input, close, reason, exits) in [
            (
                b"reject probe".as_slice(),
                false,
                "frontend stage: Exit(1)",
                vec![1],
            ),
            (
                b"(component)".as_slice(),
                false,
                "assembler stage: Exit(1)",
                vec![0, 1],
            ),
            (COMPONENT, true, "final output transfer", vec![0, 0]),
        ] {
            let trace = Rc::new(Trace::default());
            let (status, out, err) = self.invoke(&trace, input, close).await?;
            assert_ne!(status, 0);
            assert!(out.is_empty());
            let message = String::from_utf8_lossy(&err);
            assert!(message.contains(reason), "{message}");
            if exits.len() == 1 {
                assert!(message[16 * 1024..].starts_with("[truncated]"));
                assert!(message.len() < 17 * 1024);
            }
            assert_eq!(trace.launches.borrow().len(), exits.len() + 1);
            assert_eq!(trace.exits().await?, [vec![status], exits].concat());
        }
        Ok(())
    }

    pub(in crate::glia_installation) async fn retained_grants(
        &self,
        tx: &watch::Sender<Epoch>,
    ) -> Result<()> {
        let trace = Rc::new(Trace::default());
        let membrane = self.driver_graft(&trace)?;
        let saved = membrane.graft_request().send().promise.await?;
        let again = membrane.graft_request().send().promise.await?;
        for response in [&saved, &again] {
            let tools = ww::rpc::decode_exports(response.get()?.get_extras()?)?;
            assert_eq!(
                tools.iter().map(|t| t.name()).collect::<Vec<_>>(),
                ["glia.frontend", "glia.assembler"]
            );
        }
        let tool: executor::Client =
            authority::get_extra(&saved.get()?.get_extras()?, "glia.frontend")?;
        denied(
            tool.bytecode_cid_request().send().promise.await,
            PermissionDenied,
        );
        let derived = tool.clone().with_limits_request().send();
        let dependent = derived.pipeline.get_executor().spawn_request().send();
        denied(derived.promise.await, PermissionDenied);
        denied(dependent.promise.await, PermissionDenied);
        let spawn = || {
            let mut request = tool.spawn_request();
            request.get().set_pipe_stderr(true);
            request
                .get()
                .set_membrane(authority::membrane_client(tx.subscribe(), b"probe"));
            let mut args = request.get().init_args(2);
            args.set(0, "frontend");
            args.set(1, "copy");
            request.send()
        };
        // A pending private wait must not defeat cancellation on final release.
        let released = spawn().promise.await?.get()?.get_process()?;
        let observer = trace.observations.borrow().last().unwrap().clone();
        drop(released);
        assert_eq!(observer.cleanup().await, Cleanup::Confirmed(137));
        assert!(observer.request_termination().is_none());

        let pending = spawn();
        let pipe = pending.pipeline.get_process();
        let kill = pipe.kill_request().send();
        let bootstrap = pipe.bootstrap_request().send();
        let stdin = pipe.stdin_request().send().pipeline.get_stream();
        let child = pending.promise.await?.get()?.get_process()?;
        denied(kill.promise.await, PermissionDenied);
        denied(bootstrap.promise.await, PermissionDenied);
        denied(child.kill_request().send().promise.await, PermissionDenied);
        denied(
            child.clone().bootstrap_request().send().promise.await,
            PermissionDenied,
        );
        let mut write = stdin.write_request();
        write.get().set_data(b"live");
        write.send().promise.await?;
        let stdout = child
            .stdout_request()
            .send()
            .promise
            .await?
            .get()?
            .get_stream()?;
        let mut read = stdout.read_request();
        read.get().set_max_bytes(4);
        assert_eq!(read.send().promise.await?.get()?.get_data()?, b"live");

        // Return a restricted Process through the very same Executor boundary.
        // Its unlisted graft method must fail at the membrane, before the
        // Process server can receive a call for an unknown interface.
        let mut handback = tool.spawn_request();
        handback.get().set_membrane(grants::Client {
            client: child.client.clone(),
        });
        denied(handback.send().promise.await, PermissionDenied);

        let original = tx.borrow().root;
        tx.send_modify(|e| {
            e.seq += 1;
            e.root = None;
        });
        tx.send_modify(|e| e.root = original);
        denied(membrane.graft_request().send().promise.await, StaleEpoch);
        denied(tool.spawn_request().send().promise.await, StaleEpoch);
        let retained: executor::Client =
            authority::get_extra(&saved.get()?.get_extras()?, "glia.assembler")?;
        let stale = retained.spawn_request().send();
        let piped = stale.pipeline.get_process().wait_request().send();
        denied(stale.promise.await, StaleEpoch);
        denied(piped.promise.await, StaleEpoch);
        denied(child.wait_request().send().promise.await, StaleEpoch);
        denied(pipe.stdin_request().send().promise.await, StaleEpoch);
        denied(stdin.close_request().send().promise.await, StaleEpoch);
        denied(stdout.read_request().send().promise.await, StaleEpoch);
        assert_eq!(trace.grafts.get(), 2);
        assert_eq!(trace.launches.borrow().len(), 2);

        // The guest still owns a blocked child. Only the private side can
        // request cancellation and observe cleanup after retirement.
        let observation = trace.observations.borrow().last().unwrap().clone();
        observation.request_termination().unwrap().await?;
        assert_eq!(observation.cleanup().await, Cleanup::Confirmed(137));
        drop(child);
        Ok(())
    }
}
