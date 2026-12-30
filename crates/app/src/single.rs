//! One window for one folder of data: how a start finds out whether it is the
//! only one, and what it does when it is not. How a system holds the claim and
//! carries the question is in `single_mac` and `tray`.
//!
//! Nothing of the crate is used here or in `single_mac`: the test that starts
//! the real program takes both files in.

#[cfg(target_os = "macos")]
#[path = "single_mac.rs"]
pub mod mac;

use std::time::{Duration, Instant};

/// How long a second start waits for the first one, which may still be
/// starting or may be busy.
const PATIENCE: Duration = Duration::from_secs(15);

/// What a start has to do.
pub enum Claim<T> {
    /// Open the window, holding this meanwhile.
    First(T),
    /// The one that runs brought its window forward: nothing is left to do.
    Shown,
    /// One runs and does not answer. No second window is opened.
    Stuck,
}

/// How the Boxfish that may be running answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Came,
    /// There is no window of its to ask.
    NotThere,
    Silent,
}

/// `take` claims to be the only one, `ask` asks the one that is there, `wait`
/// pauses and says whether there is still time.
pub fn settle<T>(
    mut take: impl FnMut() -> Option<T>,
    mut ask: impl FnMut() -> Answer,
    mut wait: impl FnMut() -> bool,
) -> Claim<T> {
    loop {
        if let Some(only) = take() {
            // A Boxfish from before this claim holds nothing and has only the
            // window.
            return match ask() {
                Answer::Came => Claim::Shown,
                Answer::NotThere | Answer::Silent => Claim::First(only),
            };
        }
        if ask() == Answer::Came {
            return Claim::Shown;
        }
        // It is still starting, is busy, or is leaving: then the next look
        // takes its place.
        if !wait() {
            return Claim::Stuck;
        }
    }
}

/// The `wait` of [`settle`] for a real start.
pub fn patience() -> impl FnMut() -> bool {
    let until = Instant::now() + PATIENCE;
    move || {
        std::thread::sleep(Duration::from_millis(100));
        Instant::now() < until
    }
}
