use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

struct Waiter {
    priority: u8,
    seq: u64,
    tx: oneshot::Sender<()>,
}

struct Inner {
    active: usize,
    waiting: usize,
    seq: u64,
    waiters: Vec<Waiter>,
}

struct Shared {
    max_concurrent: usize,
    queue_size: usize,
    inner: Mutex<Inner>,
}

/// Why a request could not get a slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueError {
    /// The queue is full.
    Full { waiting: usize, size: usize },
    /// The request waited `waited_ms` and no slot became free.
    Timeout { waited_ms: u64 },
}

/// Bounded in-process queue in front of the backend call slots.
/// Higher priority keys go first. Requests with the same priority go in arrival order.
#[derive(Clone)]
pub struct Scheduler {
    shared: Arc<Shared>,
}

impl Scheduler {
    pub fn new(max_concurrent: u32, queue_size: u32) -> Scheduler {
        Scheduler {
            shared: Arc::new(Shared {
                max_concurrent: max_concurrent.max(1) as usize,
                queue_size: queue_size as usize,
                inner: Mutex::new(Inner {
                    active: 0,
                    waiting: 0,
                    seq: 0,
                    waiters: Vec::new(),
                }),
            }),
        }
    }

    /// Take a slot now, or wait in the queue up to `timeout`.
    pub async fn acquire(&self, priority: u8, timeout: Duration) -> Result<Permit, QueueError> {
        let started = Instant::now();
        let rx = {
            let mut inner = self
                .shared
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inner.active < self.shared.max_concurrent && inner.waiters.is_empty() {
                inner.active += 1;
                return Ok(Permit {
                    shared: self.shared.clone(),
                    waited_ms: 0,
                });
            }
            if inner.waiting >= self.shared.queue_size {
                return Err(QueueError::Full {
                    waiting: inner.waiting,
                    size: self.shared.queue_size,
                });
            }
            let (tx, rx) = oneshot::channel();
            inner.seq += 1;
            let seq = inner.seq;
            inner.waiting += 1;
            inner.waiters.push(Waiter { priority, seq, tx });
            (rx, seq)
        };

        match tokio::time::timeout(timeout, rx.0).await {
            Ok(Ok(())) => Ok(Permit {
                shared: self.shared.clone(),
                waited_ms: started.elapsed().as_millis() as u64,
            }),
            Ok(Err(_)) => Err(QueueError::Timeout {
                waited_ms: started.elapsed().as_millis() as u64,
            }),
            Err(_) => {
                let waited_ms = started.elapsed().as_millis() as u64;
                let granted = {
                    let mut inner = self
                        .shared
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match inner.waiters.iter().position(|w| w.seq == rx.1) {
                        Some(pos) => {
                            inner.waiters.remove(pos);
                            inner.waiting -= 1;
                            false
                        }
                        // A slot was handed over just as the timeout fired. Give it back.
                        None => true,
                    }
                };
                if granted {
                    release(&self.shared);
                }
                Err(QueueError::Timeout { waited_ms })
            }
        }
    }

    pub fn snapshot(&self) -> QueueSnapshot {
        let inner = self
            .shared
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        QueueSnapshot {
            active: inner.active,
            waiting: inner.waiting,
            max_concurrent: self.shared.max_concurrent,
            queue_size: self.shared.queue_size,
        }
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct QueueSnapshot {
    pub active: usize,
    pub waiting: usize,
    pub max_concurrent: usize,
    pub queue_size: usize,
}

/// Holding a permit keeps one concurrency slot. Dropping it frees the slot
/// and wakes the highest priority waiter.
pub struct Permit {
    shared: Arc<Shared>,
    waited_ms: u64,
}

impl Permit {
    pub fn waited_ms(&self) -> u64 {
        self.waited_ms
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        release(&self.shared);
    }
}

fn release(shared: &Arc<Shared>) {
    let mut inner = shared
        .inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    loop {
        // Highest priority first. For equal priority, the earliest waiter first.
        let Some(best) = inner
            .waiters
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.priority.cmp(&b.priority).then_with(|| b.seq.cmp(&a.seq)))
            .map(|(index, _)| index)
        else {
            inner.active = inner.active.saturating_sub(1);
            return;
        };
        let waiter = inner.waiters.swap_remove(best);
        inner.waiting -= 1;
        if waiter.tx.send(()).is_ok() {
            // The slot moved to this waiter, so active stays the same.
            return;
        }
    }
}
