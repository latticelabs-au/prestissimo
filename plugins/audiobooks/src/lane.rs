//! The lane: one thread that runs, in order, everything the plugin asks of the server about a
//! book playing (opening its session, reporting its place, closing it, reading its place).
//! The worker hands a piece of work over and goes on, so a slow server never holds up a key: the
//! answer comes back to the worker as [`crate::worker::Work`].
//!
//! One thread, one order: a close is never overtaken by the open of the next book, and each
//! report reaches the server after the one before it. The thread sleeps on its channel, so an
//! idle plugin costs nothing.

use std::sync::mpsc::{channel, Sender};

type Job = Box<dyn FnOnce() + Send>;

/// Hands work to the lane's thread.
pub(crate) struct Lane {
    jobs: Sender<Job>,
}

impl Lane {
    /// Starts the lane's thread (`audiobooks-net`). It ends when the lane is dropped, after the
    /// work already handed to it.
    pub(crate) fn start() -> Lane {
        let (jobs, rx) = channel::<Job>();
        let _ = std::thread::Builder::new().name("audiobooks-net".into()).spawn(move || {
            while let Ok(job) = rx.recv() {
                job();
            }
        });
        Lane { jobs }
    }

    /// Runs `job` on the lane after the work before it.
    pub(crate) fn run(&self, job: impl FnOnce() + Send + 'static) {
        let _ = self.jobs.send(Box::new(job));
    }
}
