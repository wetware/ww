//! Evidence from the scoped Process and ByteStream proxies. Only accepting
//! builds collect it. Private termination and wait never pass through here.
use super::super::Boundary;
use super::Role;
use crate::glia_installation::pipes::DRAIN_LIMIT;
use anyhow::{ensure, Context, Result};
use cid::Cid;
use std::cell::{OnceCell, RefCell};

pub(in super::super) enum Event<'a> {
    Lookup(Boundary),
    Reading(Boundary),
    Writing(Boundary),
    Waiting,
    Read(Boundary, &'a [u8]),
    Written(&'a [u8]),
    Closed,
    Waited(i32),
}

#[derive(Default, PartialEq)]
enum State {
    #[default]
    Missing,
    Ready,
    Pending,
    Done,
}

#[derive(Default)]
struct Transfer {
    input: State,
    output: State,
    diagnostic: State,
    wait: State,
}

impl Transfer {
    fn complete(&self) -> bool {
        self.input == State::Done
            && self.output == State::Done
            && self.diagnostic == State::Done
            && self.wait == State::Done
    }
}

struct Evidence {
    roles: Vec<(Role, Transfer)>,
    assembler: Vec<u8>,
}

// Opt in only for the two small source replays. These observations supply
// inputs for independent WAT builds and never participate in the seal.
#[derive(Default)]
pub(super) struct Replay {
    pub(super) core: Vec<u8>,
    pub(super) component: Vec<u8>,
}

impl Replay {
    fn observe(&mut self, role: Role, event: Event<'_>) {
        let (out, chunk) = match (role, event) {
            (Role::Frontend, Event::Read(Boundary::Stdout, bytes)) => (&mut self.core, bytes),
            (Role::Assembler, Event::Written(bytes)) => (&mut self.component, bytes),
            _ => return,
        };
        assert!(chunk.len() <= DRAIN_LIMIT - out.len());
        out.extend_from_slice(chunk);
    }
}

pub(super) struct Transfers {
    evidence: RefCell<Option<Evidence>>,
    pub(super) replay: OnceCell<RefCell<Replay>>,
    pub(super) sealed: tokio::sync::Notify,
}

impl Transfers {
    pub(super) fn new(roles: &[Role]) -> Self {
        Self {
            replay: OnceCell::new(),
            evidence: RefCell::new(Some(Evidence {
                roles: roles.iter().map(|&r| (r, Transfer::default())).collect(),
                assembler: Vec::new(),
            })),
            sealed: Default::default(),
        }
    }

    pub(super) fn assert_frontend_complete(&self) {
        let slot = self.evidence.borrow();
        let evidence = slot.as_ref().unwrap();
        if let Some((_, frontend)) = evidence.roles.iter().find(|(r, _)| *r == Role::Frontend) {
            assert!(
                frontend.complete(),
                "assembler dispatched before public frontend completion"
            );
        }
    }

    pub(super) fn record(&self, role: Role, event: Event<'_>) -> bool {
        use Boundary::{Stderr, Stdin, Stdout, Wait};
        use State::*;
        let mut slot = self.evidence.borrow_mut();
        let Some(evidence) = slot.as_mut() else {
            return false;
        };
        let Some((_, transfer)) = evidence.roles.iter_mut().find(|(r, _)| *r == role) else {
            return false;
        };
        let (pipe, from, to) = match event {
            Event::Lookup(pipe) => (pipe, Missing, Ready),
            Event::Waiting => (Wait, Missing, Pending),
            Event::Reading(pipe @ (Stdout | Stderr)) => (pipe, Ready, Pending),
            Event::Writing(Stdin) => (Stdin, Ready, Pending),
            Event::Read(pipe @ (Stdout | Stderr), chunk) => {
                if role == Role::Assembler && pipe == Stdout {
                    if chunk.len() > DRAIN_LIMIT - evidence.assembler.len() {
                        return false;
                    }
                    evidence.assembler.extend_from_slice(chunk);
                }
                (pipe, Pending, if chunk.is_empty() { Done } else { Ready })
            }
            Event::Written(_) => (Stdin, Pending, Ready),
            Event::Closed => (Stdin, Pending, Done),
            Event::Waited(0) => (Wait, Pending, Done),
            _ => return false,
        };
        let state = match pipe {
            Stdin => &mut transfer.input,
            Stdout => &mut transfer.output,
            Stderr => &mut transfer.diagnostic,
            Wait => &mut transfer.wait,
            _ => return false,
        };
        if *state != from {
            return false;
        }
        if let Some(replay) = self.replay.get() {
            replay.borrow_mut().observe(role, event);
        }
        *state = to;
        true
    }

    pub(super) fn seal(&self, launches: &[(Role, Cid)], bytes: &[u8]) -> Result<()> {
        let evidence = self.evidence.take().context("already sealed")?;
        ensure!(launches.len() == evidence.roles.len(), "wrong launch count");
        for (role, transfer) in evidence.roles {
            ensure!(
                launches.iter().filter(|(r, _)| *r == role).count() == 1,
                "wrong role"
            );
            ensure!(transfer.complete(), "incomplete transfer");
        }
        ensure!(
            !bytes.is_empty() && evidence.assembler == bytes,
            "assembler output mismatch"
        );
        self.sealed.notify_one();
        Ok(())
    }
}
