//! Hand-off of server output from any thread to the parser task.

use std::future::poll_fn;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Poll, Waker};

#[derive(Default)]
struct State {
    data: Vec<u8>,
    waker: Option<Waker>,
}

/// Bytes waiting for the parser.
#[derive(Default)]
pub(crate) struct Inbox {
    state: Mutex<State>,
    /// Bytes written but not parsed yet.
    pending: AtomicUsize,
}

impl Inbox {
    pub(crate) fn push(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.pending.fetch_add(bytes.len(), Ordering::AcqRel);
        let waker = {
            let mut state = self.state.lock().unwrap();
            state.data.extend_from_slice(bytes);
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Waits for data and takes all of it.
    pub(crate) async fn take(&self) -> Vec<u8> {
        poll_fn(|cx| {
            let mut state = self.state.lock().unwrap();
            if state.data.is_empty() {
                state.waker = Some(cx.waker().clone());
                Poll::Pending
            } else {
                Poll::Ready(std::mem::take(&mut state.data))
            }
        })
        .await
    }

    pub(crate) fn parsed(&self, bytes: usize) {
        self.pending.fetch_sub(bytes, Ordering::AcqRel);
    }

    pub(crate) fn pending(&self) -> usize {
        self.pending.load(Ordering::Acquire)
    }
}

/// A flag one side raises and the other waits for.
#[derive(Default)]
pub(crate) struct Signal {
    raised: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl Signal {
    pub(crate) fn raise(&self) {
        self.raised.store(true, Ordering::Release);
        if let Some(waker) = self.waker.lock().unwrap().take() {
            waker.wake();
        }
    }

    /// Waits until the flag is raised and lowers it.
    pub(crate) async fn wait(&self) {
        poll_fn(|cx| {
            if self.raised.swap(false, Ordering::AcqRel) {
                return Poll::Ready(());
            }
            *self.waker.lock().unwrap() = Some(cx.waker().clone());
            // The flag may have been raised between the check and storing the waker.
            if self.raised.swap(false, Ordering::AcqRel) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await
    }
}

/// Feeds server output to a terminal from any thread. Cheap to clone.
#[derive(Clone)]
pub struct TerminalWriter {
    pub(crate) inbox: Arc<Inbox>,
}

impl TerminalWriter {
    /// Queues output of the remote program. Never blocks; parsing happens in the background.
    pub fn write(&self, bytes: &[u8]) {
        self.inbox.push(bytes);
    }

    /// Bytes queued but not shown yet. A reader can pause while this is large.
    pub fn pending_bytes(&self) -> usize {
        self.inbox.pending()
    }
}
