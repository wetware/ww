//! Bounded admission for inbound long-lived connections.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::observability::EventCode;

pub const DEFAULT_MAX_INBOUND_CONNECTIONS: usize = 64;
pub const DEFAULT_TERMINAL_LOGIN_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const RESERVED_USER_TERMINALS: usize = 2;

#[derive(Clone, Debug)]
pub struct ConnectionBudget {
    semaphore: Arc<Semaphore>,
    capacity: usize,
}

impl Default for ConnectionBudget {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_INBOUND_CONNECTIONS)
            .expect("default inbound connection limit is non-zero")
    }
}

impl ConnectionBudget {
    pub fn new(capacity: usize) -> Result<Self, InvalidConnectionLimit> {
        if capacity == 0 {
            return Err(InvalidConnectionLimit);
        }
        Ok(Self {
            semaphore: Arc::new(Semaphore::new(capacity)),
            capacity,
        })
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn active(&self) -> usize {
        self.capacity - self.semaphore.available_permits()
    }

    pub fn try_acquire(&self) -> Result<ConnectionPermit, ConnectionLimitReached> {
        Arc::clone(&self.semaphore)
            .try_acquire_owned()
            .map(ConnectionPermit)
            .map_err(|_| ConnectionLimitReached {
                capacity: self.capacity,
            })
    }
}

pub struct ConnectionPermit(OwnedSemaphorePermit);

impl ConnectionPermit {
    /// Retire the slot when a child can no longer certify cleanup.
    pub(crate) fn forget(self) {
        self.0.forget();
    }
}

/// One aggregate per Host, shared across grafts and generations. Application
/// VATs also need a subordinate permit even when no user Terminal is bound.
#[derive(Clone, Debug)]
pub(crate) struct VatBudget {
    aggregate: ConnectionBudget,
    applications: Option<ConnectionBudget>,
}

/// The driver owns both charges through disconnect and teardown.
pub(crate) struct VatPermit {
    _aggregate: ConnectionPermit,
    _application: Option<ConnectionPermit>,
}

impl VatBudget {
    pub(crate) fn new(aggregate: ConnectionBudget, reserve: usize) -> Self {
        let capacity = aggregate.capacity();
        let reserve = reserve.min(capacity - 1);
        let applications = (reserve != 0).then(|| {
            ConnectionBudget::new(capacity - reserve).expect("one application permit retained")
        });
        Self {
            aggregate,
            applications,
        }
    }

    pub(crate) fn has_reserve(&self) -> bool {
        self.applications.is_some()
    }

    pub(crate) fn usage(&self) -> (usize, usize) {
        let active = self.aggregate.active();
        (
            self.applications
                .as_ref()
                .map_or(active, ConnectionBudget::active),
            active,
        )
    }

    pub(crate) fn try_application(&self) -> Option<VatPermit> {
        // Taking the subordinate permit first leaves the reserved capacity
        // available even while an ordinary admission is in progress.
        let Ok(application) = self
            .applications
            .as_ref()
            .map(ConnectionBudget::try_acquire)
            .transpose()
        else {
            self.reject(if self.aggregate.active() == self.aggregate.capacity() {
                EventCode::RpcRejected
            } else {
                EventCode::RpcApplicationFull
            });
            return None;
        };
        self.acquire(application)
    }

    pub(crate) fn try_terminal(&self) -> Option<VatPermit> {
        debug_assert!(self.has_reserve());
        self.acquire(None)
    }

    fn acquire(&self, application: Option<ConnectionPermit>) -> Option<VatPermit> {
        let Ok(aggregate) = self.aggregate.try_acquire() else {
            drop(application);
            self.reject(EventCode::RpcRejected);
            return None;
        };
        Some(VatPermit {
            _aggregate: aggregate,
            _application: application,
        })
    }

    fn reject(&self, code: EventCode) {
        let (application_active, active) = self.usage();
        let capacity = self.aggregate.capacity();
        let application_capacity = self
            .applications
            .as_ref()
            .map_or(capacity, ConnectionBudget::capacity);
        tracing::warn!(
            event_code = code as u16,
            active,
            capacity,
            application_active,
            application_capacity,
            "rejecting VAT connection: live permit limit reached"
        );
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidConnectionLimit;

impl fmt::Display for InvalidConnectionLimit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("inbound connection limit must be greater than zero")
    }
}

impl std::error::Error for InvalidConnectionLimit {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConnectionLimitReached {
    pub capacity: usize,
}

impl fmt::Display for ConnectionLimitReached {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "inbound connection limit reached (capacity {})",
            self.capacity
        )
    }
}

impl std::error::Error for ConnectionLimitReached {}

/// Build the operator-configured inbound connection budget.
pub fn inbound_connection_budget() -> ConnectionBudget {
    let configured = std::env::var("WW_MAX_INBOUND_RPC_CONNECTIONS").ok();
    let capacity = parse_inbound_connection_limit(configured.as_deref());
    ConnectionBudget::new(capacity).expect("validated non-zero connection limit")
}

/// Read the operator-configured deadline for completing Terminal login.
pub fn terminal_login_timeout() -> Duration {
    let configured = std::env::var("WW_TERMINAL_LOGIN_TIMEOUT_SECS").ok();
    parse_terminal_login_timeout(configured.as_deref())
}

pub fn parse_inbound_connection_limit(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.parse::<usize>().ok())
        .filter(|capacity| *capacity > 0)
        .unwrap_or(DEFAULT_MAX_INBOUND_CONNECTIONS)
}

pub fn parse_terminal_login_timeout(raw: Option<&str>) -> Duration {
    raw.and_then(|value| value.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_TERMINAL_LOGIN_TIMEOUT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_capacity_is_64() {
        assert_eq!(
            ConnectionBudget::default().capacity(),
            DEFAULT_MAX_INBOUND_CONNECTIONS
        );
    }

    #[test]
    fn zero_capacity_is_rejected() {
        assert!(ConnectionBudget::new(0).is_err());
    }

    #[test]
    fn applications_cannot_borrow_idle_user_terminal_capacity() {
        for (capacity, ordinary) in [(1, 1), (2, 1), (3, 1), (4, 2), (64, 62)] {
            let budget = VatBudget::new(
                ConnectionBudget::new(capacity).unwrap(),
                RESERVED_USER_TERMINALS,
            );
            let successor = budget.clone();
            assert_eq!(budget.has_reserve(), capacity > 1);
            let applications: Vec<_> = (0..ordinary)
                .map(|_| budget.try_application().unwrap())
                .collect();
            assert!(successor.try_application().is_none());
            assert_eq!(successor.usage(), (ordinary, ordinary));
            let terminals: Vec<_> = (ordinary..capacity)
                .map(|_| successor.try_terminal().unwrap())
                .collect();
            assert_eq!(budget.usage(), (ordinary, capacity));
            if budget.has_reserve() {
                assert!(budget.try_terminal().is_none());
            }
            drop((terminals, applications));
            assert_eq!(successor.usage(), (0, 0));
        }
    }

    #[test]
    fn aggregate_refusal_returns_the_application_charge() {
        let budget = VatBudget::new(ConnectionBudget::new(3).unwrap(), 2);
        let mut terminals: Vec<_> = (0..3).map(|_| budget.try_terminal().unwrap()).collect();
        assert!(budget.try_application().is_none());
        assert_eq!(budget.usage(), (0, 3));
        terminals.pop();
        let application = budget.try_application().unwrap();
        assert_eq!(budget.usage(), (1, 3));
        drop((terminals, application));
        assert_eq!(budget.usage(), (0, 0));
    }

    #[test]
    fn concurrent_last_slot_has_one_winner() {
        let budget = ConnectionBudget::new(1).unwrap();
        let first = budget.clone();
        let second = budget.clone();
        let (left, right) = std::thread::scope(|scope| {
            let left = scope.spawn(move || first.try_acquire());
            let right = scope.spawn(move || second.try_acquire());
            (left.join().unwrap(), right.join().unwrap())
        });
        assert_ne!(left.is_ok(), right.is_ok());
        assert_eq!(budget.active(), 1);
    }

    #[test]
    fn dropping_permit_releases_capacity() {
        let budget = ConnectionBudget::new(1).unwrap();
        let permit = budget.try_acquire().unwrap();
        assert!(budget.try_acquire().is_err());
        drop(permit);
        assert!(budget.try_acquire().is_ok());
    }

    #[test]
    fn configured_limits_accept_valid_values_and_reject_zero() {
        assert_eq!(
            parse_inbound_connection_limit(None),
            DEFAULT_MAX_INBOUND_CONNECTIONS
        );
        assert_eq!(parse_inbound_connection_limit(Some("7")), 7);
        assert_eq!(
            parse_inbound_connection_limit(Some("0")),
            DEFAULT_MAX_INBOUND_CONNECTIONS
        );
        assert_eq!(
            parse_terminal_login_timeout(None),
            DEFAULT_TERMINAL_LOGIN_TIMEOUT
        );
        assert_eq!(
            parse_terminal_login_timeout(Some("3")),
            Duration::from_secs(3)
        );
        assert_eq!(
            parse_terminal_login_timeout(Some("0")),
            DEFAULT_TERMINAL_LOGIN_TIMEOUT
        );
    }

    #[tokio::test]
    async fn cancellation_releases_capacity() {
        let budget = ConnectionBudget::new(1).unwrap();
        let permit = budget.try_acquire().unwrap();
        let task = tokio::spawn(async move {
            let _permit = permit;
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        assert!(budget.try_acquire().is_err());
        task.abort();
        let _ = task.await;
        assert!(budget.try_acquire().is_ok());
    }
}
