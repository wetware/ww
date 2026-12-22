pub use glia_stdio::meter::snapshot;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

static INPUT: AtomicUsize = AtomicUsize::new(0);
static CHECKED: AtomicUsize = AtomicUsize::new(0);
static CHECK_WORK: AtomicUsize = AtomicUsize::new(0);

pub fn input() {
    INPUT.store(snapshot().1, Relaxed);
}
pub fn checked(work: u32) {
    CHECKED.store(snapshot().1, Relaxed);
    CHECK_WORK.store((super::profile::WORK - work) as usize, Relaxed);
}
pub fn report((pages0, live0): (usize, usize), output: usize, work: u32) -> Vec<u8> {
    let (pages, live) = snapshot();
    let input = INPUT.load(Relaxed);
    let checked = CHECKED.load(Relaxed);
    let (peak, allocated) = glia_stdio::meter::totals();
    let (read, write) = glia_stdio::meter::transfers();
    let check = CHECK_WORK.load(Relaxed);
    let total = (super::profile::WORK - work) as usize;
    let lower = total - check;
    format!("meter,{pages0},{pages},{live0},{input},{checked},{output},{peak},{live},{check},{lower},{total},{allocated},{read},{write}\n")
        .into_bytes()
}
