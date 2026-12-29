//! Go's `source.Limiter` (`limiter.go`): requests at least an interval apart, under the
//! clock and sleep of the client's options. Go's process-wide `SharedLimiter` is one
//! `Arc<Limiter>` shared by the clients of a site; Go's cancelled context is [`Cancel`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use super::{Error, Now, Sleep};

/// A cancellation flag shared by the clones of a client's options (Go's cancelled
/// `context`).
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    #[must_use]
    pub fn new() -> Cancel {
        Cancel::default()
    }

    /// Sets the flag: the next limiter wait fails with `Error::Cancelled`.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Clears the flag.
    pub fn reset(&self) {
        self.0.store(false, Ordering::SeqCst);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Go's `Limiter`: requests at least `interval` apart. Callers reserve consecutive slots,
/// so concurrent callers queue up in order. Methods take `&self`, so an `Arc<Limiter>` is
/// shared by the clients of one site.
pub struct Limiter {
    interval: Duration,
    now: Now,
    sleep: Sleep,
    /// The earliest start of the next slot, since the epoch.
    next: Mutex<Duration>,
}

impl Limiter {
    #[must_use]
    pub fn new(interval: Duration, now: Now, sleep: Sleep) -> Limiter {
        Limiter {
            interval,
            now,
            sleep,
            next: Mutex::new(Duration::ZERO),
        }
    }

    #[must_use]
    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// Takes the next slot: `slot = max(next, now)`, `next = slot + interval`; returns the
    /// wait until the slot (`slot - now`).
    pub fn reserve(&self) -> Duration {
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        let now = (self.now)();
        let slot = (*next).max(now);
        *next = slot.saturating_add(self.interval);
        slot.saturating_sub(now)
    }

    /// Go's `Wait`: reserves the slot, then fails with `Error::Cancelled` when `cancel` is
    /// set (the slot stays taken), else sleeps until the slot. A sleep already started is
    /// not interrupted.
    ///
    /// # Errors
    /// `Error::Cancelled` when `cancel` is set.
    pub async fn wait(&self, cancel: &Cancel) -> Result<(), Error> {
        let d = self.reserve();
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if !d.is_zero() {
            (self.sleep)(d).await;
        }
        Ok(())
    }

    /// Go's `Delay`: pushes the next free slot out to at least `d` from now (after a 429 or
    /// 5xx answer).
    pub fn delay(&self, d: Duration) {
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        let t = (self.now)().saturating_add(d);
        if t > *next {
            *next = t;
        }
    }
}
