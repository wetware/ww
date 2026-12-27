use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use tokio::sync::{mpsc, Notify};
use topic_probe::lifecycle_capnp::{control, Command};

pub(crate) struct CellSnapshot {
    pub(crate) revision: u64,
    pub(crate) interfaces: Vec<(u64, Vec<Vec<u8>>)>,
}

// Separate control capability for deterministic guest-side barriers.
pub(crate) struct Control {
    commands: tokio::sync::Mutex<mpsc::Receiver<Command>>,
    pub(crate) waiting: Notify,
    pub(crate) entered: RefCell<Vec<u64>>,
    pub(crate) started: Notify,
    pub(crate) connected: RefCell<Vec<bool>>,
    pub(crate) connected_started: Notify,
    pub(crate) snapshot: RefCell<Option<CellSnapshot>>,
    pub(crate) listeners_started: Notify,
    block: bool,
    pub(crate) pending: Cell<bool>,
    pub(crate) settled: Notify,
    pub(crate) release: Notify,
    pub(crate) fail: Cell<bool>,
}

// Independent of the native worker. Count the callback's nested RPC
// until it returns or the connection drops the server future.
struct Pending<'a>(&'a Control);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        assert!(self.0.pending.replace(false));
        self.0.settled.notify_one();
    }
}

impl control::Server for Control {
    async fn next(
        self: Rc<Self>,
        _: control::NextParams,
        mut results: control::NextResults,
    ) -> capnp::Result<()> {
        self.waiting.notify_one();
        let command = self.commands.lock().await.recv().await.unwrap();
        results.get().set_command(command);
        Ok(())
    }

    async fn entered(
        self: Rc<Self>,
        params: control::EnteredParams,
        _: control::EnteredResults,
    ) -> capnp::Result<()> {
        assert!(!self.pending.replace(true));
        let _pending = Pending(&self);
        self.entered.borrow_mut().push(params.get()?.get_sequence());
        self.started.notify_one();
        if self.block {
            self.release.notified().await;
        }
        if self.fail.get() {
            return Err(capnp::Error::failed("fixture callback failed".into()));
        }
        Ok(())
    }

    async fn connected(
        self: Rc<Self>,
        params: control::ConnectedParams,
        _: control::ConnectedResults,
    ) -> capnp::Result<()> {
        self.connected
            .borrow_mut()
            .push(params.get()?.get_connected());
        self.connected_started.notify_one();
        Ok(())
    }

    async fn listeners(
        self: Rc<Self>,
        params: control::ListenersParams,
        _: control::ListenersResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let mut interfaces = Vec::new();
        for row in params.get_interfaces()? {
            let mut suffixes = Vec::new();
            for suffix in row.get_suffixes()? {
                suffixes.push(suffix?.to_vec());
            }
            interfaces.push((row.get_generation(), suffixes));
        }
        self.snapshot.replace(Some(CellSnapshot {
            revision: params.get_revision(),
            interfaces,
        }));
        self.listeners_started.notify_one();
        Ok(())
    }
}

impl Control {
    pub(crate) fn new(block: bool) -> (Rc<Self>, mpsc::Sender<Command>) {
        let (commands, rx) = mpsc::channel(1);
        let control = Rc::new(Control {
            commands: tokio::sync::Mutex::new(rx),
            waiting: Notify::new(),
            entered: Default::default(),
            started: Notify::new(),
            connected: Default::default(),
            connected_started: Notify::new(),
            snapshot: Default::default(),
            listeners_started: Notify::new(),
            block,
            pending: Cell::new(false),
            settled: Notify::new(),
            release: Notify::new(),
            fail: Cell::new(false),
        });
        (control, commands)
    }
}
