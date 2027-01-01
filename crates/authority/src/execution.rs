use crate::{system_capnp::execution_issuer, EpochGuard, UserId};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

/// A Host-local issuer bound to a single registration epoch and ceiling.
pub trait ExecutionIssuer {
    fn begin(&self) -> capnp::Result<ExecutionAttempt>;

    fn begin_for(&self, _verified: ed25519_dalek::VerifyingKey) -> capnp::Result<ExecutionAttempt> {
        self.begin()
    }
}

type Activation = Box<dyn FnOnce(UserId)>;

/// The issuer can only stage Host constructors while its attempt exists.
/// A retained RPC reference never keeps pending components alive after abort.
pub struct PendingExecution(Weak<RefCell<Vec<Activation>>>);

impl PendingExecution {
    /// Reject a retained issuer before doing image validation or copying bytes.
    pub fn check_open(&self) -> capnp::Result<()> {
        self.0
            .upgrade()
            .map(|_| ())
            .ok_or_else(|| capnp::Error::failed("execution issuer closed".into()))
    }

    /// Register an infallible, synchronous Host grant constructor.
    /// No I/O, RPC dispatch or epoch watch borrow is allowed during activation.
    pub fn stage(&self, activate: impl FnOnce(UserId) + 'static) -> capnp::Result<()> {
        self.0
            .upgrade()
            .ok_or_else(|| capnp::Error::failed("execution issuer closed".into()))?
            .borrow_mut()
            .push(Box::new(activate));
        Ok(())
    }
}

/// Keep this unique handle across authorization. Dropping it aborts issuance.
#[must_use]
pub struct ExecutionAttempt {
    pub issuer: execution_issuer::Client,
    /// Available Wasm Runtime and whether its provisioned sources may be used.
    /// None withholds the Wasm backend. Never disclose the selection list.
    pub wasm_runtime: Option<bool>,
    /// Prepared containers only. Never implies permission to acquire images.
    pub container_runtime: bool,
    /// Host offers independently issued image acquisition. Never implies
    /// execution authority or permission for a prepared image.
    pub container_store: bool,
    pub applications: Vec<(&'static str, capnp::capability::Client)>,
    guard: EpochGuard,
    pending: Rc<RefCell<Vec<Activation>>>,
}

impl ExecutionAttempt {
    pub fn new(
        guard: EpochGuard,
        make_issuer: impl FnOnce(PendingExecution) -> execution_issuer::Client,
    ) -> Self {
        let pending = Rc::default();
        let issuer = make_issuer(PendingExecution(Rc::downgrade(&pending)));
        Self {
            issuer,
            wasm_runtime: None,
            container_runtime: false,
            container_store: false,
            applications: Vec::new(),
            guard,
            pending,
        }
    }

    /// Synchronously close all issuer aliases before accepting the decision.
    pub fn seal(self) -> ExecutionCommitment {
        ExecutionCommitment {
            guard: self.guard,
            pending: self.pending.take(),
        }
    }
}

/// Host only. No wire capability can activate, reopen or rebind a grant.
/// Dropping the commitment without installing the session aborts the batch.
#[must_use]
pub struct ExecutionCommitment {
    guard: EpochGuard,
    pending: Vec<Activation>,
}

impl ExecutionCommitment {
    /// Terminal supplies its existing watch borrow. Never reborrow the
    /// channel while a publisher could be waiting to advance the epoch.
    pub(crate) fn commit_in_epoch(
        self,
        user: UserId,
        channel: &tokio::sync::watch::Receiver<crate::Epoch>,
        current: &tokio::sync::watch::Ref<'_, crate::Epoch>,
        install: impl FnOnce() -> capnp::Result<()>,
    ) -> capnp::Result<()> {
        if !self.guard.receiver.same_channel(channel) || current.seq != self.guard.issued_seq {
            return Err(crate::stale_epoch_error("execution issuance epoch expired"));
        }
        install()?;
        for activate in self.pending {
            activate(user);
        }
        Ok(())
    }

    /// Stand in for Terminal's commit section in Host launcher tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn commit_for_test(
        self,
        user: UserId,
        install: impl FnOnce() -> capnp::Result<()>,
    ) -> capnp::Result<()> {
        let channel = self.guard.receiver.clone();
        let current = channel.borrow();
        self.commit_in_epoch(user, &channel, &current, install)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    struct LoginIssuer;
    impl execution_issuer::Server for LoginIssuer {}

    fn attempt() -> (ExecutionAttempt, PendingExecution, Rc<Cell<Option<UserId>>>) {
        let activated = Rc::new(Cell::new(None));
        let mut staging = None;
        let attempt = ExecutionAttempt::new(EpochGuard::fixed(crate::Epoch::zero()), |pending| {
            let target = activated.clone();
            pending.stage(move |id| target.set(Some(id))).unwrap();
            staging = Some(pending);
            capnp_rpc::new_client(LoginIssuer)
        });
        (attempt, staging.unwrap(), activated)
    }

    #[test]
    fn dropping_either_handle_releases_pending_resources_despite_retained_offer() {
        for seal in [false, true] {
            let (attempt, retained, target) = attempt();
            let resource = Rc::new(());
            let weak = Rc::downgrade(&resource);
            retained.stage(move |_| drop(resource)).unwrap();
            assert!(weak.upgrade().is_some());
            if seal {
                let commitment = attempt.seal();
                assert!(weak.upgrade().is_some());
                drop(commitment);
            } else {
                drop(attempt);
            }
            assert!(weak.upgrade().is_none());
            assert!(retained.check_open().is_err());
            assert_eq!(target.get(), None);
        }
    }

    #[test]
    fn equal_sequence_on_another_channel_cannot_commit() {
        let (attempt, _, target) = attempt();
        let other = EpochGuard::fixed(crate::Epoch::zero());
        let key = ed25519_dalek::SigningKey::from_bytes(&[1; 32]);
        let id = UserId::from_public_key(&key.verifying_key()).unwrap();
        assert!(attempt
            .seal()
            .commit_in_epoch(id, &other.receiver, &other.receiver.borrow(), || panic!(
                "wrong terminal"
            ))
            .is_err());
        assert_eq!(target.get(), None);
    }

    #[test]
    fn only_a_successful_install_activates_the_sealed_attempt() {
        let key = ed25519_dalek::SigningKey::from_bytes(&[1; 32]);
        let id = UserId::from_public_key(&key.verifying_key()).unwrap();
        let (first, retained, failed) = attempt();
        let (second, _, success) = attempt();
        let sealed = first.seal();
        assert!(retained.stage(|_| panic!()).is_err());
        assert!(sealed
            .commit_for_test(id, || Err(capnp::Error::failed("install failed".into())))
            .is_err());
        second
            .seal()
            .commit_for_test(id, || {
                assert_eq!(success.get(), None);
                Ok(())
            })
            .unwrap();
        assert_eq!(success.get(), Some(id));
        assert_eq!(failed.get(), None);
    }
}
