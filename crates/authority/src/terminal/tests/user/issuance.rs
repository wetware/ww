use super::{policy_cell::Reply, *};
use crate::{
    system_capnp::execution_issuer, ExecutionAttempt, ExecutionIssuer, PendingExecution,
    RegisteredPolicy,
};
use tokio::sync::Notify;

struct LoginIssuer;
impl execution_issuer::Server for LoginIssuer {}

// Retain each staging handle and observe exactly which attempt activated.
// A constructor holds one reference until activation or abort.
struct Issuer {
    epoch: EpochGuard,
    attempts: RefCell<Vec<PendingExecution>>,
    activated: Rc<RefCell<Vec<(usize, UserId)>>>,
    resource: Rc<()>,
    fail: Cell<bool>,
    wrong_epoch: Cell<bool>,
}

impl ExecutionIssuer for Issuer {
    fn begin(&self) -> capnp::Result<ExecutionAttempt> {
        if self.fail.get() {
            return Err(Error::failed("private issuer failure".into()));
        }
        let guard = if self.wrong_epoch.get() {
            EpochGuard::fixed(test_epoch(self.epoch.issued_seq))
        } else {
            self.epoch.clone()
        };
        Ok(ExecutionAttempt::new(guard, |pending| {
            let resource = self.resource.clone();
            let activated = self.activated.clone();
            let index = self.attempts.borrow().len();
            pending
                .stage(move |user| {
                    activated.borrow_mut().push((index, user));
                    drop(resource);
                })
                .unwrap();
            self.attempts.borrow_mut().push(pending);
            capnp_rpc::new_client(LoginIssuer)
        }))
    }
}

impl Issuer {
    fn new(rx: &watch::Receiver<Epoch>) -> Rc<Self> {
        Rc::new(Self {
            epoch: guard(rx),
            attempts: RefCell::default(),
            activated: Rc::default(),
            resource: Rc::new(()),
            fail: Cell::new(false),
            wrong_epoch: Cell::new(false),
        })
    }

    fn registration(self: &Rc<Self>, reply: Reply) -> RegisteredPolicy {
        RegisteredPolicy {
            policy: capnp_rpc::new_client(reply),
            issuer: Some(self.clone()),
        }
    }

    fn assert_closed(&self, count: usize) {
        let attempts = self.attempts.borrow();
        assert_eq!(attempts.len(), count);
        assert!(attempts.iter().all(|a| a.check_open().is_err()));
        assert_eq!(Rc::strong_count(&self.resource), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn failed_decisions_discard_attempts_and_invalid_proofs_never_begin() {
    use auth_capnp::LoginStatus::*;
    let (tx, rx) = watch::channel(test_epoch(1));
    let issuer = Issuer::new(&rx);
    let server = |reply| {
        capnp_rpc::new_client(TerminalServer::with_registered_policy(
            host(),
            guard(&rx),
            issuer.registration(reply),
        ))
    };
    let terminal = server(Reply::Granted);
    assert_eq!(
        login_with(&terminal, capnp_rpc::new_client(super::InvalidProof::Host))
            .await
            .err(),
        Some(InvalidProof)
    );
    issuer.fail.set(true);
    assert_eq!(login(&terminal, 3).await.err(), Some(BackendUnavailable));
    issuer.fail.set(false);
    issuer.assert_closed(0);
    for (index, (reply, status)) in [
        (Reply::Denied, Denied),
        (Reply::InvalidId, BackendUnavailable),
        (Reply::MissingSession, BackendUnavailable),
        (Reply::Disconnected, BackendUnavailable),
        (Reply::Pending, TimedOut),
        (Reply::Advance(tx), StaleEpoch),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(login(&server(reply), 3).await.err(), Some(status));
        issuer.assert_closed(index + 1);
        assert!(issuer.activated.borrow().is_empty());
    }
}

#[tokio::test]
async fn failed_commit_restores_single_use_and_does_not_notify() {
    let (_tx, rx) = watch::channel(test_epoch(1));
    let issuer = Issuer::new(&rx);
    let (notify, mut granted) = oneshot::channel();
    let terminal: Terminal = capnp_rpc::new_client(
        TerminalServer::with_registered_policy(
            host(),
            guard(&rx),
            issuer.registration(Reply::Granted),
        )
        .single_use()
        .with_grant_notifier(notify),
    );
    issuer.wrong_epoch.set(true);
    let mut request = terminal.login_request();
    request
        .get()
        .set_signer(crate::user_terminal_signer(&host(), credential(3)));
    let error = request.send().promise.await.err().unwrap();
    assert_eq!(call_failure_code(&error), Some(CallFailureCode::StaleEpoch));
    assert_eq!(granted.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    issuer.assert_closed(1);
    issuer.wrong_epoch.set(false);
    login(&terminal, 3).await.unwrap();
    granted.try_recv().unwrap();
    issuer.assert_closed(2);
    assert_eq!(*issuer.activated.borrow(), [(1, user(1))]);
}

#[derive(Clone, Copy)]
enum Race {
    Cancel,
    Disconnect,
    SupervisorExit,
    Retire,
    Replace,
    Deadline,
    PolicyDeadline,
    OtherLogin,
}

#[tokio::test(start_paused = true)]
async fn losing_attempts_cannot_activate_after_policy_returns() {
    use auth_capnp::LoginStatus;
    for race in [
        Race::Cancel,
        Race::Disconnect,
        Race::SupervisorExit,
        Race::Retire,
        Race::Replace,
        Race::Deadline,
        Race::PolicyDeadline,
        Race::OtherLogin,
    ] {
        let (tx, rx) = watch::channel(test_epoch(1));
        let issuer = Issuer::new(&rx);
        let gate = Arc::new(KernelReadyGate::new(rx.clone()).for_generation(1, true));
        gate.bind_generation(1);
        gate.begin_registration().unwrap();
        let entered = Rc::new(Notify::new());
        let resume = Rc::new(Notify::new());
        let slot = std::cell::OnceCell::new();
        gate.register_policy(
            &slot,
            issuer.registration(Reply::PauseFirst(
                entered.clone(),
                resume.clone(),
                Cell::new(true),
            )),
        )
        .unwrap();
        gate.kernel_ready().unwrap();
        let closed = Rc::new(Cell::new(false));
        let disconnected = closed.clone();
        let (notify, mut granted) = oneshot::channel();
        let duration = if matches!(race, Race::PolicyDeadline) {
            DEFAULT_POLICY_TIMEOUT + Duration::from_secs(1)
        } else {
            Duration::from_secs(1)
        };
        let terminal: Terminal = capnp_rpc::new_client(
            TerminalServer::with_registered_policy(host(), guard(&rx), slot.into_inner().unwrap())
                .with_user_admission(
                    gate.clone(),
                    Instant::now() + duration,
                    move || disconnected.get(),
                    notify,
                ),
        );

        let mut request = terminal.login_request();
        request
            .get()
            .set_signer(crate::user_terminal_signer(&host(), credential(3)));
        let mut first = request.send().promise;
        tokio::select! {
            _ = entered.notified() => {}
            _ = &mut first => panic!("policy did not pause"),
        }
        issuer.attempts.borrow()[0].check_open().unwrap();
        let expected = match race {
            Race::Cancel => {
                drop(first);
                issuer.assert_closed(1);
                assert!(issuer.activated.borrow().is_empty());
                continue;
            }
            Race::Disconnect => {
                closed.set(true);
                None
            }
            Race::SupervisorExit => {
                granted.close();
                None
            }
            Race::Retire => {
                gate.clear();
                Some(LoginStatus::StaleEpoch)
            }
            Race::Replace => {
                // Commit a fresh login before the old policy can reply.
                gate.clear();
                tx.send_replace(test_epoch(2));
                let next = Arc::new(gate.for_generation(2, true));
                next.bind_generation(2);
                next.begin_registration().unwrap();
                let fresh = Issuer::new(&rx);
                let slot = std::cell::OnceCell::new();
                next.register_policy(&slot, fresh.registration(Reply::Granted))
                    .unwrap();
                next.kernel_ready().unwrap();
                let (notify, mut installed) = oneshot::channel();
                let replacement: Terminal = capnp_rpc::new_client(
                    TerminalServer::with_registered_policy(
                        host(),
                        guard(&rx),
                        slot.into_inner().unwrap(),
                    )
                    .with_user_admission(
                        next,
                        Instant::now() + duration,
                        || false,
                        notify,
                    ),
                );
                login(&replacement, 3).await.unwrap();
                installed.try_recv().unwrap();
                fresh.assert_closed(1);
                assert_eq!(*fresh.activated.borrow(), [(0, user(1))]);
                Some(LoginStatus::StaleEpoch)
            }
            Race::Deadline => {
                tokio::time::advance(duration).await;
                Some(LoginStatus::TimedOut)
            }
            Race::PolicyDeadline => {
                // Resume the policy at its deadline while admission is still open.
                tokio::time::advance(DEFAULT_POLICY_TIMEOUT).await;
                Some(LoginStatus::TimedOut)
            }
            Race::OtherLogin => {
                login(&terminal, 3).await.unwrap();
                granted.try_recv().unwrap();
                Some(LoginStatus::Denied)
            }
        };
        resume.notify_one();
        match first.await {
            Ok(reply) => {
                let result = reply.get().unwrap();
                assert_eq!(Some(result.get_status().unwrap()), expected);
                assert!(!result.has_session());
            }
            Err(error) => {
                assert!(expected.is_none());
                assert_eq!(error.kind, capnp::ErrorKind::Disconnected);
            }
        }
        if matches!(race, Race::OtherLogin) {
            issuer.assert_closed(2);
            assert_eq!(*issuer.activated.borrow(), [(1, user(1))]);
        } else {
            issuer.assert_closed(1);
            assert!(issuer.activated.borrow().is_empty());
            assert!(granted.try_recv().is_err());
        }
    }
}
