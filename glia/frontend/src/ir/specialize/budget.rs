use super::{Failure, Result};

/// Per-attempt allowances. The caller also supplies the remaining shared work.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub bodies: usize,
    pub pending: usize,
    pub operations: usize,
    pub calls: usize,
    pub bytes: usize,
}

#[derive(Default, Debug)]
pub(crate) struct Usage {
    pub peak_pending: usize,
    pub calls: usize,
    pub requested: usize,
}

pub(super) struct Budget<'w> {
    pub algebraic: bool,
    pub phrase_bits: bool,
    pub work: &'w mut u32,
    pub limits: Limits,
    pub usage: Usage,
}

impl<'w> Budget<'w> {
    pub fn new(work: &'w mut u32, limits: Limits) -> Self {
        Self {
            algebraic: false,
            phrase_bits: false,
            work,
            limits,
            usage: Usage::default(),
        }
    }

    pub fn charge(&mut self, units: usize) -> Result<()> {
        if units > *self.work as usize {
            *self.work = 0;
            return Err(Failure::WorkLimit);
        }
        *self.work -= units as u32;
        Ok(())
    }

    pub fn call(&mut self) -> Result<()> {
        if self.usage.calls >= self.limits.calls {
            return Err(Failure::CallLimit);
        }
        self.usage.calls += 1;
        Ok(())
    }

    // Excludes the active task and body. Count the new item before queuing it.
    pub fn pending(&mut self, bodies: usize, tasks: usize) -> Result<()> {
        let live = bodies.saturating_add(tasks);
        if live >= self.limits.pending {
            return Err(Failure::PendingLimit);
        }
        self.usage.peak_pending = self.usage.peak_pending.max(live.saturating_add(1));
        Ok(())
    }

    pub fn storage(&mut self, bytes: usize) -> Result<()> {
        if bytes > self.limits.bytes.saturating_sub(self.usage.requested) {
            return Err(Failure::StorageLimit);
        }
        self.usage.requested += bytes;
        Ok(())
    }

    // Charge the full new buffer, even for an in-place growth. This bounds
    // cumulative requests as well as overlap with buffers being replaced.
    fn reserve<T>(&mut self, v: &mut Vec<T>, count: usize) -> Result<()> {
        let bytes = count
            .checked_mul(size_of::<T>())
            .ok_or(Failure::StorageLimit)?;
        if bytes > self.limits.bytes.saturating_sub(self.usage.requested) {
            return Err(Failure::StorageLimit);
        }
        self.usage.requested += bytes;
        v.try_reserve_exact(count - v.len())
            .map_err(|_| Failure::Allocation)
    }

    pub fn enqueue<T>(&mut self, v: &mut Vec<T>, item: T) -> Result<()> {
        self.pending(0, v.len())?;
        self.push(v, item)
    }

    pub fn push<T>(&mut self, v: &mut Vec<T>, item: T) -> Result<()> {
        self.charge(1)?;
        if v.len() == v.capacity() {
            self.charge(v.len())?;
            let count = v.len().checked_mul(2).ok_or(Failure::StorageLimit)?.max(4);
            self.reserve(v, count)?;
        }
        v.push(item);
        Ok(())
    }
}

#[cfg(test)]
impl Default for Limits {
    fn default() -> Self {
        Self {
            bodies: 4096,
            pending: 16384,
            operations: 65536,
            calls: 32768,
            bytes: 8 << 20,
        }
    }
}
