//! Host-local PID0 generation readiness state.
//!
//! PID0's process-local graft binds the generation. The Host commits the
//! current generation after initialize succeeds. Readiness consumers read the gate.

use std::{
    cell::OnceCell,
    rc::Rc,
    sync::{Arc, Mutex},
};

use tokio::sync::watch;

use crate::{system_capnp::auth_policy, Epoch, ExecutionIssuer};

/// One worker-local policy and its execution authority for this generation.
/// Publication uses one slot so neither can be observed independently.
#[derive(Clone)]
pub struct RegisteredPolicy {
    pub policy: auth_policy::Client,
    pub issuer: Option<Rc<dyn ExecutionIssuer>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KernelReadyError {
    NotBound,
    StaleGeneration,
    MissingPolicy,
    DuplicatePolicy,
    RegistrationClosed,
}

/// Authoritative readiness for trusted PID0's current graft generation.
pub struct KernelReadyGate {
    epoch_rx: watch::Receiver<Epoch>,
    state: Arc<Mutex<KernelReadyState>>,
    generation: Option<u64>,
    auth_required: bool,
}

#[derive(Default)]
struct KernelReadyState {
    retired_seq: Option<u64>,
    bound_seq: Option<u64>,
    committed_seq: Option<u64>,
    registration: Registration,
}

#[derive(Default)]
enum Registration {
    #[default]
    Disabled,
    Open,
    Checking,
    Installed,
    Closed,
}

impl KernelReadyGate {
    pub fn new(epoch_rx: watch::Receiver<Epoch>) -> Self {
        Self {
            epoch_rx,
            state: Arc::default(),
            generation: None,
            auth_required: false,
        }
    }

    /// Give one PID0 and its registrar a view that cannot commit or clear a successor.
    pub fn for_generation(&self, seq: u64, auth_required: bool) -> Self {
        Self {
            epoch_rx: self.epoch_rx.clone(),
            state: self.state.clone(),
            generation: Some(seq),
            auth_required,
        }
    }

    /// Only a generation selected from an FHS with a policy needs this gate
    /// on the existing authenticated command listener.
    pub fn requires_policy(&self) -> bool {
        self.auth_required
    }

    /// Bind readiness to the authoritative generation used for one local PID0 graft.
    pub fn bind_generation(&self, issued_seq: u64) {
        let mut state = self.state.lock().expect("kernel readiness gate poisoned");
        // The root graft already holds the authoritative epoch borrow. Do not
        // borrow it recursively while a publisher may be waiting.
        if self.generation.is_some_and(|seq| seq != issued_seq)
            || state.bound_seq.is_some_and(|bound| issued_seq < bound)
            || state.retired_seq.is_some_and(|seq| issued_seq <= seq)
        {
            return;
        }
        if state.bound_seq != Some(issued_seq) {
            state.registration = if self.auth_required {
                Registration::Open
            } else {
                Registration::Disabled
            };
            state.bound_seq = Some(issued_seq);
        }
        state.committed_seq = None;
    }

    /// Close readiness when the trusted PID0 execution stops.
    pub fn clear(&self) {
        let mut state = self.state.lock().expect("kernel readiness gate poisoned");
        // An in-flight graft can outlive cancellation until the root RPC
        // stops. It must not reopen this generation, even before retirement
        // reaches the epoch channel. Leave a newer binding untouched.
        state.retired_seq = state.retired_seq.max(self.generation);
        if self.generation.is_none() || self.generation == state.bound_seq {
            state.bound_seq = None;
            state.committed_seq = None;
            state.registration = Registration::Closed;
        }
    }

    /// Reserve the single attempt before asking the candidate service to
    /// acknowledge readiness. A failed or cancelled handshake stays unready.
    pub fn begin_registration(&self) -> Result<(), KernelReadyError> {
        self.with_registration(|registration| match registration {
            Registration::Open => {
                *registration = Registration::Checking;
                Ok(())
            }
            Registration::Checking | Registration::Installed => {
                Err(KernelReadyError::DuplicatePolicy)
            }
            _ => Err(KernelReadyError::RegistrationClosed),
        })
    }

    /// Publish the worker-local registration and commit the handshake under
    /// the same epoch borrow. The gate itself must remain Send + Sync.
    pub fn register_policy(
        &self,
        slot: &OnceCell<RegisteredPolicy>,
        policy: RegisteredPolicy,
    ) -> Result<(), KernelReadyError> {
        self.with_registration(|registration| {
            if !matches!(registration, Registration::Checking) {
                return Err(KernelReadyError::RegistrationClosed);
            }
            slot.set(policy)
                .map_err(|_| KernelReadyError::DuplicatePolicy)?;
            *registration = Registration::Installed;
            Ok(())
        })
    }

    fn with_registration(
        &self,
        apply: impl FnOnce(&mut Registration) -> Result<(), KernelReadyError>,
    ) -> Result<(), KernelReadyError> {
        let current = self.epoch_rx.borrow();
        let mut state = self.state.lock().expect("kernel readiness gate poisoned");
        if self.generation != Some(current.seq) {
            return Err(KernelReadyError::StaleGeneration);
        }
        if state.bound_seq != self.generation || state.committed_seq.is_some() {
            return Err(KernelReadyError::RegistrationClosed);
        }
        apply(&mut state.registration)
    }

    /// Whether trusted PID0 committed the currently authoritative generation.
    ///
    /// Holding the epoch borrow through the state read prevents an epoch
    /// publisher from interleaving between the two observations.
    pub fn is_ready(&self) -> bool {
        let current = self.epoch_rx.borrow();
        self.while_ready(&self.epoch_rx, &current, || ()).is_some()
    }

    /// Keep a synchronous session commit ordered with `clear`. The caller
    /// must hold the given channel's epoch borrow and must not re-enter the gate.
    pub(crate) fn while_ready<T>(
        &self,
        channel: &watch::Receiver<Epoch>,
        current: &watch::Ref<'_, Epoch>,
        commit: impl FnOnce() -> T,
    ) -> Option<T> {
        if !self.epoch_rx.same_channel(channel)
            || self.generation.is_some_and(|seq| seq != current.seq)
        {
            return None;
        }
        let state = self.state.lock().ok()?;
        (state.committed_seq == Some(current.seq)).then(commit)
    }

    /// Commit the locally bound generation if it is still authoritative.
    ///
    /// The watch borrow remains live through the comparison and state commit,
    /// preventing an epoch publisher from interleaving between those actions.
    pub fn kernel_ready(&self) -> Result<(), KernelReadyError> {
        self.kernel_ready_with_post_commit(|| {})
    }

    fn kernel_ready_with_post_commit(
        &self,
        post_commit: impl FnOnce(),
    ) -> Result<(), KernelReadyError> {
        let current = self.epoch_rx.borrow();
        let mut state = self.state.lock().expect("kernel readiness gate poisoned");
        let bound_seq = state.bound_seq.ok_or(KernelReadyError::NotBound)?;
        if bound_seq != current.seq || self.generation.is_some_and(|seq| seq != bound_seq) {
            return Err(KernelReadyError::StaleGeneration);
        }
        if matches!(
            state.registration,
            Registration::Open | Registration::Checking | Registration::Closed
        ) {
            state.registration = Registration::Closed;
            return Err(KernelReadyError::MissingPolicy);
        }
        state.committed_seq = Some(bound_seq);
        drop(state);
        post_commit();
        drop(current);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn epoch(seq: u64) -> Epoch {
        Epoch {
            seq,
            head: Vec::new(),
            root: None,
        }
    }

    #[test]
    fn session_commit_holds_the_current_generation_open_until_installation_finishes() {
        let (_tx, rx) = watch::channel(epoch(1));
        let (_other_tx, other) = watch::channel(epoch(1));
        let gate = KernelReadyGate::new(rx.clone()).for_generation(1, false);
        gate.bind_generation(1);
        gate.kernel_ready().unwrap();
        assert!(gate
            .while_ready(&other, &other.borrow(), || panic!())
            .is_none());
        let current = rx.borrow();
        assert_eq!(
            gate.while_ready(&rx, &current, || gate.state.try_lock().is_err()),
            Some(true),
        );
        gate.clear();
        assert!(gate.while_ready(&rx, &current, || panic!()).is_none());
    }

    #[test]
    fn registration_closes_at_initialize_even_on_a_missing_policy() {
        let (_tx, rx) = watch::channel(epoch(1));
        let gate = KernelReadyGate::new(rx).for_generation(1, true);
        let closed = Err(KernelReadyError::RegistrationClosed);
        assert_eq!(gate.begin_registration(), closed);
        gate.bind_generation(1);
        assert_eq!(gate.kernel_ready(), Err(KernelReadyError::MissingPolicy));
        gate.bind_generation(1);
        assert_eq!(gate.begin_registration(), closed);
        assert_eq!(gate.kernel_ready(), Err(KernelReadyError::MissingPolicy));
        assert!(!gate.is_ready());
    }

    #[test]
    fn registration_is_single_use_and_cleanup_is_generation_local() {
        let (tx, rx) = watch::channel(epoch(1));
        let observer = KernelReadyGate::new(rx);
        let first = observer.for_generation(1, true);
        first.bind_generation(1);
        struct Policy;
        impl crate::system_capnp::auth_policy::Server for Policy {}
        let slot = std::cell::OnceCell::new();
        first.begin_registration().unwrap();
        assert_eq!(
            first.begin_registration(),
            Err(KernelReadyError::DuplicatePolicy)
        );
        first
            .register_policy(
                &slot,
                RegisteredPolicy {
                    policy: capnp_rpc::new_client(Policy),
                    issuer: None,
                },
            )
            .unwrap();
        assert!(slot.get().is_some());
        assert!(!observer.is_ready());
        first.bind_generation(1);
        assert_eq!(
            first.begin_registration(),
            Err(KernelReadyError::DuplicatePolicy)
        );
        first.kernel_ready().unwrap();
        assert!(observer.is_ready());
        assert_eq!(
            first.begin_registration(),
            Err(KernelReadyError::RegistrationClosed)
        );
        tx.send_replace(epoch(2));
        assert!(!observer.is_ready());
        let second = observer.for_generation(2, false);
        second.bind_generation(2);
        assert_eq!(
            second.begin_registration(),
            Err(KernelReadyError::RegistrationClosed)
        );
        second.kernel_ready().unwrap();
        first.bind_generation(1);
        assert!(!first.is_ready());
        assert_eq!(
            first.begin_registration(),
            Err(KernelReadyError::StaleGeneration)
        );
        assert_eq!(first.kernel_ready(), Err(KernelReadyError::StaleGeneration));
        first.clear();
        assert!(observer.is_ready());
    }

    #[test]
    fn commits_only_the_bound_current_generation() {
        let (_tx, rx) = watch::channel(epoch(7));
        let gate = KernelReadyGate::new(rx);
        assert!(!gate.is_ready());
        assert_eq!(gate.kernel_ready(), Err(KernelReadyError::NotBound));
        gate.bind_generation(7);
        assert!(!gate.is_ready());
        assert_eq!(gate.kernel_ready(), Ok(()));
        assert!(gate.is_ready());
    }

    #[test]
    fn stale_generation_fails_without_committing_and_rebind_succeeds() {
        let (tx, rx) = watch::channel(epoch(1));
        let gate = KernelReadyGate::new(rx);
        gate.bind_generation(1);
        tx.send_replace(epoch(2));
        assert_eq!(gate.kernel_ready(), Err(KernelReadyError::StaleGeneration));
        assert!(!gate.is_ready());
        gate.bind_generation(2);
        assert_eq!(gate.kernel_ready(), Ok(()));
        assert!(gate.is_ready());
    }

    #[test]
    fn binding_a_generation_closes_a_previous_commit_until_pid0_recommits() {
        let (_tx, rx) = watch::channel(epoch(1));
        let gate = KernelReadyGate::new(rx);
        gate.bind_generation(1);
        gate.kernel_ready().unwrap();
        assert!(gate.is_ready());

        gate.bind_generation(1);
        assert!(!gate.is_ready());
        gate.kernel_ready().unwrap();
        assert!(gate.is_ready());
    }

    #[test]
    fn generation_zero_is_fail_closed_until_pid0_commits() {
        let (_tx, rx) = watch::channel(epoch(0));
        let gate = KernelReadyGate::new(rx);
        assert!(!gate.is_ready());
        gate.bind_generation(0);
        assert!(!gate.is_ready());
        gate.kernel_ready().unwrap();
        assert!(gate.is_ready());
    }

    #[test]
    fn pid0_exit_clears_a_committed_generation() {
        let (_tx, rx) = watch::channel(epoch(1));
        let gate = KernelReadyGate::new(rx);
        gate.bind_generation(1);
        gate.kernel_ready().unwrap();
        assert!(gate.is_ready());

        gate.clear();
        assert!(!gate.is_ready());
        assert_eq!(gate.kernel_ready(), Err(KernelReadyError::NotBound));
    }

    #[test]
    fn kernel_ready_holds_authoritative_borrow_through_commit() {
        let (tx, rx) = watch::channel(epoch(1));
        let gate = std::sync::Arc::new(KernelReadyGate::new(rx));
        gate.bind_generation(1);

        let (stored_tx, stored_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let ready_gate = gate.clone();
        let ready = std::thread::spawn(move || {
            ready_gate
                .kernel_ready_with_post_commit(|| {
                    stored_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                })
                .unwrap();
        });
        stored_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("kernel_ready reached its post-commit hook");
        assert!(
            gate.is_ready(),
            "kernel_ready must commit before the test hook"
        );

        let (publisher_started_tx, publisher_started_rx) = std::sync::mpsc::channel();
        let (published_tx, published_rx) = std::sync::mpsc::channel();
        let publisher = std::thread::spawn(move || {
            publisher_started_tx.send(()).unwrap();
            tx.send_replace(epoch(2));
            published_tx.send(()).unwrap();
        });
        publisher_started_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("epoch publisher started");
        assert!(published_rx
            .recv_timeout(std::time::Duration::from_millis(25))
            .is_err(),
            "epoch publication must remain blocked after the readiness commit while kernel_ready holds the borrow"
        );

        release_tx.send(()).unwrap();
        ready.join().unwrap();
        published_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        publisher.join().unwrap();
        assert_eq!(gate.epoch_rx.borrow().seq, 2);
    }
}
