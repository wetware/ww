//! Exercise independent builds through the handle API. The only argument
//! to invoke besides input is the fixture's stdout fault switch.
use super::*;
use crate::glia_installation::admission::{capacity::Phase, delegation::supervision::Boundary};
use authority::Epoch;
use tokio::sync::watch;

const COMPONENT: &[u8] = include_bytes!("../fixtures/counted-start-component.wat");
const CORE: &[u8] = include_bytes!("abi/alembic.wat");

async fn identity(tool: &executor::Client) -> capnp::Result<Cid> {
    let reply = tool.bytecode_cid_request().send().promise.await?;
    parse_identity(reply.get()?.get_cid()?)
}

async fn tool(graft: &grants::Client, name: &str) -> capnp::Result<executor::Client> {
    let reply = graft.graft_request().send().promise.await?;
    let extras = reply.get()?.get_extras()?;
    authority::get_extra(&extras, name)
}

impl Admitted<'_> {
    // Core and component have identical role budgets. Neither role equality
    // nor equal bytecode identifies the admission that owns the reservation.
    pub(in crate::glia_installation) async fn independent_wat(
        &self,
        other: &Admitted<'_>,
    ) -> Result<()> {
        let pool = &self.grant.generation.pool;
        let a = self.begin()?;
        let b = other.begin()?;
        assert_eq!(pool.available(), 1);
        assert!(std::ptr::eq(a.admitted, self));
        assert!(std::ptr::eq(b.admitted, other));
        assert!(!std::ptr::eq(a.admitted, other));
        assert!(!Rc::ptr_eq(&a.reservation, &b.reservation));

        // Hold one claim until the other build has finished and returned its slots.
        let (entered, release) = a.trace().hold(Role::Driver, Boundary::BeforeDispatch);
        let mut first = Box::pin(a.invoke(COMPONENT, false));
        tokio::select! {
            ready = entered => ready?,
            result = &mut first => panic!("missing driver preparation: {result:?}"),
        }
        let input = if other.grant.mode == Mode::CoreWat {
            CORE
        } else {
            COMPONENT
        };
        // A second invocation cannot borrow B's unused driver role.
        let error = a.invoke(input, false).await.unwrap_err();
        assert_eq!(
            error.downcast::<capnp::Error>()?.kind,
            capnp::ErrorKind::Overloaded
        );
        assert!(a.trace().launches.borrow().is_empty());
        assert!(b.trace().launches.borrow().is_empty());
        assert_eq!(pool.available(), 1);
        assert_eq!(pool.count(Role::Driver, Phase::Preparing), 1);
        assert_eq!(pool.count(Role::Driver, Phase::Reserved), 1);
        let (code, _, err) = b.invoke(input, false).await?;
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
        assert_eq!(b.trace().exits().await?, [0, 0]);
        assert_eq!(pool.available(), 3);
        assert_eq!(pool.count(Role::Driver, Phase::Preparing), 1);
        assert_eq!(pool.count(Role::Assembler, Phase::Reserved), 1);
        assert!(a.trace().launches.borrow().is_empty());
        assert!(a.trace().build.cause.get().is_none());
        release.send(()).unwrap();
        assert_eq!(first.await?.0, 0);
        assert_eq!(a.trace().exits().await?, [0, 0]);
        for (build, admitted) in [(&a, self), (&b, other)] {
            let driver = identity(&admitted.driver).await?;
            let assembler = identity(&admitted.assembler).await?;
            assert_eq!(
                *build.trace().launches.borrow(),
                [(Role::Driver, driver), (Role::Assembler, assembler)]
            );
        }
        assert_eq!(pool.available(), 5);
        Ok(())
    }

    pub(in crate::glia_installation) async fn retained_reservation(
        &self,
        next: &Admitted<'_>,
    ) -> Result<()> {
        let pool = &self.grant.generation.pool;
        let old = self.begin()?;
        let graft = old.driver_graft()?;
        let source = self.grant.mode == Mode::Source;
        let name = if source {
            "glia.frontend"
        } else {
            "glia.assembler"
        };
        let tools = [tool(&graft, name).await?, tool(&graft, name).await?];
        let saved = old.reservation.clone();
        let live = if source {
            // Two source plans cannot fit. Reuse the released slots while
            // both old frontend capabilities remain reachable.
            assert!(next
                .begin()
                .is_err_and(|e| e.kind == capnp::ErrorKind::Overloaded));
            assert_eq!(pool.available(), 2);
            drop(old);
            next.begin()?
        } else {
            let live = next.begin()?;
            assert_eq!(pool.available(), 1);
            drop(old);
            live
        };
        let free = if source { 2 } else { 3 };
        assert_eq!(pool.available(), free);
        // Keep the new driver's backend reply pending while both retained
        // clients attempt to spend their original, now closed, role slot.
        let (entered, release) = live.trace().hold(Role::Driver, Boundary::BeforeReply);
        let mut caller = Box::pin(live.invoke(COMPONENT, false));
        tokio::select! {
            ready = entered => ready?,
            result = &mut caller => panic!("missing reply: {result:?}"),
        }
        assert!(graft.graft_request().send().promise.await.is_err());
        for tool in tools {
            let err = tool
                .spawn_request()
                .send()
                .promise
                .await
                .err()
                .expect("closed role");
            assert!(err.to_string().contains("build stopped"), "{err}");
        }
        assert_eq!(saved.trace.grafts.get(), 2);
        assert!(saved.trace.launches.borrow().is_empty());
        assert_eq!(pool.count(Role::Driver, Phase::ReplyPending), 1);
        assert_eq!(pool.available(), free);
        assert!(live.trace().build.cause.get().is_none());
        release.send(()).unwrap();
        assert_eq!(caller.await?.0, 0);
        assert_eq!(live.trace().exits().await?, vec![0; next.grant.roles.len()]);
        assert_eq!(pool.available(), 5);
        Ok(())
    }

    pub(in crate::glia_installation) async fn retire_preparation(
        &self,
        tx: &watch::Sender<Epoch>,
        replacement: &Admitted<'_>,
    ) -> Result<()> {
        let pool = &self.grant.generation.pool;
        let old = self.begin()?;
        let live = replacement.begin()?;
        let a = &old.reservation.binding;
        let b = &live.reservation.binding;
        assert_eq!(
            (a.guard.issued_seq, a.root, a.descriptor),
            (b.guard.issued_seq, b.root, b.descriptor)
        );
        assert!(!a.guard.receiver.same_channel(&b.guard.receiver));
        let graft = old.driver_graft()?;
        let tool = tool(&graft, "glia.assembler").await?;
        let mut request = tool.spawn_request();
        request
            .get()
            .set_membrane(authority::membrane_client(tx.subscribe(), b"probe"));
        let (entered, release) = old.trace().hold(Role::Assembler, Boundary::BeforeDispatch);
        let mut pending = request.send().promise;
        tokio::select! {
            ready = entered => ready?,
            _ = &mut pending => panic!("missing assembler preparation"),
        }
        tx.send_modify(|e| e.seq += 1);
        assert!(old.invoke(COMPONENT, false).await.is_err());
        assert_eq!(old.trace().build.cause.get(), Some(Cause::Retired));
        assert!(graft.graft_request().send().promise.await.is_err());
        assert_eq!(pool.available(), 2); // Only the unused driver returned.
        assert_eq!(pool.count(Role::Assembler, Phase::Preparing), 1);
        let error = pending.await.err().expect("retired stage dispatched");
        assert!(release.is_closed());
        assert_eq!(
            membrane::call_failure_code(&error),
            Some(membrane::CallFailureCode::StaleEpoch)
        );
        assert_eq!(pool.available(), 3);
        for build in [&old, &live] {
            assert!(build.trace().launches.borrow().is_empty());
            assert!(build.trace().observations.borrow().is_empty());
        }
        assert!(live.trace().build.cause.get().is_none());
        assert_eq!(live.invoke(COMPONENT, false).await?.0, 0);
        assert_eq!(live.trace().exits().await?, [0, 0]);
        assert_eq!(pool.available(), 5);
        Ok(())
    }
}
