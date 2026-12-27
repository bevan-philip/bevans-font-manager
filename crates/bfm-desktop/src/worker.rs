//! The shared database handle and the threads that use it.
//!
//! `rusqlite::Connection` is `Send` but not `Sync`, so the handle is a mutex
//! rather than a read/write lock. Library work and specimen loads both take
//! it, which serialises them, and restore taking it waits for any specimen
//! load to finish.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use bfm_core::CancelToken;
use bfm_core::db::{self, Connection, Database, DbError};
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use futures::stream::ReadyChunks;

/// The open library, or `Closed` while restore swaps the file (and after a
/// failed reopen).
pub enum LibraryState {
    Open(Database),
    Closed,
}

#[derive(Clone)]
pub struct Library {
    state: Arc<Mutex<LibraryState>>,
    path: PathBuf,
}

#[derive(Debug, thiserror::Error)]
#[error("the font library is not open")]
pub struct LibraryClosed;

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    Closed(#[from] LibraryClosed),
}

impl Library {
    pub fn new(database: Database) -> Self {
        let path = database.path().to_path_buf();
        Self {
            state: Arc::new(Mutex::new(LibraryState::Open(database))),
            path,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn lock(&self) -> MutexGuard<'_, LibraryState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `work` with the open database, holding the lock throughout.
    pub fn with<T>(&self, work: impl FnOnce(&mut Database) -> T) -> Result<T, LibraryClosed> {
        match &mut *self.lock() {
            LibraryState::Open(database) => Ok(work(database)),
            LibraryState::Closed => Err(LibraryClosed),
        }
    }

    /// Runs `work` with a connection that only reads.
    pub fn read<T>(&self, work: impl FnOnce(&Connection) -> T) -> Result<T, ReadError> {
        Ok(self.with(|database| work(database.conn()))?)
    }

    /// Closes the connection and runs `swap` while no one can use it, then
    /// reopens the library if its file exists. A failed file swap therefore
    /// never silently creates an empty library.
    pub fn swap_file<T>(&self, swap: impl FnOnce(&Path) -> T) -> (T, Result<(), ReopenError>) {
        let mut state = self.lock();
        if let LibraryState::Open(database) = std::mem::replace(&mut *state, LibraryState::Closed) {
            // A close error leaves nothing to recover; the swap reports its own.
            let _ = database.close();
        }
        let swapped = swap(&self.path);
        let reopened = if self.path.exists() {
            db::open(&self.path)
                .map(|opened| *state = LibraryState::Open(opened.database))
                .map_err(ReopenError::Open)
        } else {
            Err(ReopenError::Missing(self.path.clone()))
        };
        (swapped, reopened)
    }

    /// Drops the connection. Called once every worker has finished.
    pub fn close(&self) {
        let mut state = self.lock();
        if let LibraryState::Open(database) = std::mem::replace(&mut *state, LibraryState::Closed) {
            let _ = database.close();
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReopenError {
    #[error("the library file {} is missing; it was not recreated", .0.display())]
    Missing(PathBuf),
    #[error("reopen the library: {0}")]
    Open(DbError),
}

/// Background threads and the token that cancels them when the window closes.
#[derive(Clone, Default)]
pub struct Workers {
    cancel: CancelToken,
    handles: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

/// The workers have shut down, so no new work starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutDown;

/// How work spawned on the workers ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome<T> {
    Done(T),
    /// The thread panicked before producing a result.
    Panicked,
    /// The workers shut down while the work ran; its result is discarded.
    ShutDown,
}

impl Workers {
    /// Runs `work` on a new thread and resolves to how it ended, or refuses
    /// to start once the workers have shut down.
    pub fn spawn<T, F>(
        &self,
        work: F,
    ) -> Result<impl Future<Output = Outcome<T>> + use<T, F>, ShutDown>
    where
        T: Send + 'static,
        F: FnOnce(&CancelToken) -> T + Send + 'static,
    {
        let result = self.start(work)?;
        let cancel = self.cancel.clone();
        Ok(async move { conclude(&cancel, result.await) })
    }

    /// [`Self::spawn`] for work that reports progress as it runs.
    pub fn spawn_reporting<P, T, F>(&self, work: F) -> Result<Reporting<P, T>, ShutDown>
    where
        P: Send + 'static,
        T: Send + 'static,
        F: FnOnce(&CancelToken, &dyn Fn(P)) -> T + Send + 'static,
    {
        let (reporter, reports) = mpsc::unbounded();
        let result = self.start(move |cancel| {
            work(cancel, &|progress| {
                // The receiver only goes away with the `Reporting`.
                let _ = reporter.unbounded_send(progress);
            })
        })?;
        Ok(Reporting {
            reports: reports.ready_chunks(256),
            result,
            cancel: self.cancel.clone(),
        })
    }

    /// Starts `work` on a new thread; the receiver yields its result, or is
    /// cancelled if the thread panics.
    fn start<T: Send + 'static>(
        &self,
        work: impl FnOnce(&CancelToken) -> T + Send + 'static,
    ) -> Result<oneshot::Receiver<T>, ShutDown> {
        if self.cancel.is_cancelled() {
            return Err(ShutDown);
        }
        let (sender, receiver) = oneshot::channel();
        let cancel = self.cancel.clone();
        let handle = std::thread::spawn(move || {
            let _ = sender.send(work(&cancel));
        });
        let mut handles = self.handles.lock().unwrap_or_else(PoisonError::into_inner);
        handles.retain(|h| !h.is_finished());
        handles.push(handle);
        Ok(receiver)
    }

    /// Cancels outstanding work and waits for every thread to finish.
    pub fn shutdown(&self) {
        self.cancel.cancel();
        self.wait_idle();
    }

    /// Waits for every thread started so far to finish, without cancelling
    /// it, so a test can wait for exactly the work it started. Returns
    /// whether there was a thread to wait for.
    pub fn wait_idle(&self) -> bool {
        let handles =
            std::mem::take(&mut *self.handles.lock().unwrap_or_else(PoisonError::into_inner));
        let waited = !handles.is_empty();
        for handle in handles {
            let _ = handle.join();
        }
        waited
    }
}

/// Running work that reports progress. Each [`Reporting::next`] takes it
/// one step on, until it finishes.
pub struct Reporting<P, T> {
    reports: ReadyChunks<mpsc::UnboundedReceiver<P>>,
    result: oneshot::Receiver<T>,
    cancel: CancelToken,
}

pub enum Step<P, T> {
    /// The latest of the reports that arrived together, and the work, still
    /// running.
    Progress(P, Reporting<P, T>),
    Finished(Outcome<T>),
}

impl<P, T> Reporting<P, T> {
    /// Waits for the next reports or the end of the work. The reports end
    /// when the work does, since its thread owns their sender, so every
    /// report comes before the outcome.
    pub async fn next(mut self) -> Step<P, T> {
        while let Some(mut batch) = self.reports.next().await {
            if self.cancel.is_cancelled() {
                return Step::Finished(Outcome::ShutDown);
            }
            if let Some(latest) = batch.pop() {
                return Step::Progress(latest, self);
            }
        }
        Step::Finished(conclude(&self.cancel, self.result.await))
    }
}

fn conclude<T>(cancel: &CancelToken, result: Result<T, oneshot::Canceled>) -> Outcome<T> {
    match result {
        _ if cancel.is_cancelled() => Outcome::ShutDown,
        Ok(value) => Outcome::Done(value),
        Err(oneshot::Canceled) => Outcome::Panicked,
    }
}

#[cfg(test)]
mod tests {
    use futures::executor::block_on;

    use super::*;

    #[test]
    fn work_resolves_to_its_result() {
        let workers = Workers::default();
        let job = workers.spawn(|_| 7).unwrap();
        assert_eq!(block_on(job), Outcome::Done(7));
    }

    #[test]
    fn a_panicking_thread_resolves_to_panicked() {
        let workers = Workers::default();
        let job = workers.spawn(|_| -> u8 { panic!("boom") }).unwrap();
        assert_eq!(block_on(job), Outcome::Panicked);
    }

    #[test]
    fn work_that_outlives_the_workers_is_discarded() {
        let workers = Workers::default();
        let job = workers.spawn(|_| 7).unwrap();
        workers.shutdown();
        assert_eq!(block_on(job), Outcome::ShutDown);
    }

    /// Runs `job` to the end, collecting what it reported on the way.
    fn drive<P, T>(mut job: Reporting<P, T>) -> (Vec<P>, Outcome<T>) {
        let mut reports = Vec::new();
        loop {
            match block_on(job.next()) {
                Step::Progress(latest, rest) => {
                    reports.push(latest);
                    job = rest;
                }
                Step::Finished(outcome) => return (reports, outcome),
            }
        }
    }

    #[test]
    fn reports_come_before_the_outcome_and_end_on_the_latest() {
        let workers = Workers::default();
        let job = workers
            .spawn_reporting(|_, report| {
                (1..=3).for_each(report);
                "done"
            })
            .unwrap();
        let (reports, outcome) = drive(job);
        assert_eq!(reports.last(), Some(&3));
        assert!(reports.is_sorted());
        assert_eq!(outcome, Outcome::Done("done"));
    }

    #[test]
    fn reporting_work_that_outlives_the_workers_is_discarded() {
        let workers = Workers::default();
        let job = workers.spawn_reporting(|_, report| report(1)).unwrap();
        workers.shutdown();
        assert_eq!(drive(job), (Vec::new(), Outcome::ShutDown));
    }

    #[test]
    fn waiting_for_idle_joins_the_running_work_and_leaves_it_be() {
        let workers = Workers::default();
        assert!(!workers.wait_idle());
        let job = workers.spawn(|cancel| cancel.is_cancelled()).unwrap();
        assert!(workers.wait_idle());
        assert!(!workers.wait_idle());
        assert_eq!(block_on(job), Outcome::Done(false));
    }

    #[test]
    fn no_work_starts_after_shutdown() {
        let workers = Workers::default();
        workers.shutdown();
        assert!(workers.spawn(|_| 7).is_err());
        assert!(workers.spawn_reporting(|_, _: &dyn Fn(u8)| 7).is_err());
    }
}
