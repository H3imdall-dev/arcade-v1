//! A pause point for bulk work (init installs: storing blocks, the tx index, the coin set, the
//! rules replay). The host (arcaded) installs a hook that may sleep a while, e.g. so a chain
//! following its tip on the same drive is not starved of disk reads. With no hook nothing waits.
//! Called between units of work, never inside a read or write transaction.

use std::sync::OnceLock;

type Hook = Box<dyn Fn(u16) + Send + Sync>;
static HOOK: OnceLock<Hook> = OnceLock::new();

/// Installs the hook (once; later calls are ignored).
pub fn set_hook(f: impl Fn(u16) + Send + Sync + 'static) {
    let _ = HOOK.set(Box::new(f));
}

/// Bulk work on chain `c` may go on (after the hook's wait, if any).
pub fn wait(c: u16) {
    if let Some(h) = HOOK.get() {
        h(c);
    }
}

std::thread_local! {
    static LOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
static LOWER: OnceLock<fn()> = OnceLock::new();

/// The calling thread runs at the lowest priority, and `lower` is how a thread gets there (the
/// service's). Linux hands a thread's priority to the threads it starts; Windows does not, so the
/// service calls this there, and workers started here call [`worker_started`].
pub fn mark_low(lower: fn()) {
    let _ = LOWER.set(lower);
    LOW.with(|l| l.set(true));
}

/// What a worker thread started by the calling thread runs first: the lowest priority when the
/// calling thread has it (see [`mark_low`]), else nothing.
pub fn worker_started() -> impl Fn() + Copy + Send + Sync {
    let low = LOW.with(|l| l.get());
    move || {
        if let (true, Some(f)) = (low, LOWER.get()) {
            f();
        }
    }
}
