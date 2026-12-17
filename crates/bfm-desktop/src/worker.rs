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
use bfm_core::db::{self, Database, DbError};
use futures::channel::oneshot;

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
    pub fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }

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
        let handles =
            std::mem::take(&mut *self.handles.lock().unwrap_or_else(PoisonError::into_inner));
        for handle in handles {
            let _ = handle.join();
        }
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

    #[test]
    fn no_work_starts_after_shutdown() {
        let workers = Workers::default();
        workers.shutdown();
        assert!(workers.spawn(|_| 7).is_err());
    }
}
