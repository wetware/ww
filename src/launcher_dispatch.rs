//! One dispatch per restricted lineage, independent of capacity and image caches.
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Default)]
pub(crate) struct Dispatch(Option<Rc<Cell<bool>>>);

impl Dispatch {
    pub(crate) fn restrict(&self, single_use: bool) -> Self {
        if single_use && self.0.is_none() {
            Self(Some(Rc::new(Cell::new(false))))
        } else {
            self.clone()
        }
    }

    pub(crate) fn check(&self) -> capnp::Result<()> {
        if self.0.as_ref().is_some_and(|spent| spent.get()) {
            return Err(capnp::Error::failed("executor allocation exhausted".into()));
        }
        Ok(())
    }

    // Both servers run on a LocalSet. Call under current_epoch with no
    // yield before dispatch. Aliases may have raced during preparation.
    pub(crate) fn consume(&self) -> capnp::Result<()> {
        self.check()?;
        if let Some(spent) = &self.0 {
            spent.set(true);
        }
        Ok(())
    }
}
