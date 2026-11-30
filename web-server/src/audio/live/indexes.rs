//! The page indexes of the live recordings people are listening to.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use sakiot_hls::{Fault, OggIndex};
use tracing::error;

use crate::errors::AppError;

/// How long an index is kept after its last request. Players re-read a live
/// playlist every 2 s, so by then nobody is listening, and an index rebuilt
/// later reads only page headers (about 50 ms for 8.8 hours).
const IDLE: Duration = Duration::from_secs(10 * 60);

/// One [`OggIndex`] per recording file, kept while it is listened to.
///
/// Each request brings its recording's index up to date, which reads only the
/// pages written since the last request.
#[derive(Default)]
pub struct LiveIndexes {
    entries: Mutex<HashMap<PathBuf, Entry>>,
}

struct Entry {
    index: Arc<Mutex<OggIndex>>,
    used: Instant,
}

impl LiveIndexes {
    /// Brings the index of the recording at `path` up to date, then calls
    /// `read` with it and the open file, off the async runtime.
    ///
    /// A recording that is not Opus is a bad request. A bad page stops the
    /// index before it, for good, and is logged when the index first meets it;
    /// what came before it is still served.
    pub(crate) async fn read<T: Send + 'static>(
        &self,
        path: &Path,
        read: impl FnOnce(&OggIndex, &File) -> Result<T, AppError> + Send + 'static,
    ) -> Result<T, AppError> {
        let index = self.index(path, Instant::now());
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || {
            let file = File::open(&path).map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => AppError::FileNotFound,
                _ => AppError::IoError(error),
            })?;
            let mut index = index.lock().unwrap_or_else(PoisonError::into_inner);
            let faulted = index.fault().is_some();
            index.update(&file)?;
            match index.fault() {
                Some(Fault::NotOpus | Fault::MappingFamily(_)) => {
                    return Err(AppError::BadRequest("unsupported codec".into()));
                }
                Some(Fault::Corrupt { offset, reason }) if !faulted => {
                    error!(
                        path = %path.display(),
                        offset,
                        reason,
                        "live recording has a bad page; its stream stops before it"
                    );
                }
                _ => {}
            }
            read(&index, &file)
        })
        .await
        .map_err(|_| AppError::InternalError)?
    }

    /// The index for `path` at `now`, created if there is none. Indexes idle
    /// for [`IDLE`] are dropped first.
    fn index(&self, path: &Path, now: Instant) -> Arc<Mutex<OggIndex>> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|_, entry| now.saturating_duration_since(entry.used) < IDLE);
        let entry = entries.entry(path.to_owned()).or_insert_with(|| Entry {
            index: Arc::default(),
            used: now,
        });
        entry.used = now;
        entry.index.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_index_is_kept_while_used_and_dropped_once_idle() {
        let indexes = LiveIndexes::default();
        let start = Instant::now();
        let a = Path::new("a.ogg");
        let b = Path::new("b.ogg");

        let first = indexes.index(a, start);
        let later = start + IDLE - Duration::from_secs(1);
        assert!(Arc::ptr_eq(&first, &indexes.index(a, later)));

        // `a` was used at `later`, so it outlives `IDLE` from `start`.
        indexes.index(b, later + Duration::from_secs(2));
        assert!(Arc::ptr_eq(&first, &indexes.index(a, start + IDLE)));

        // A request for another recording sweeps `a` once it has idled.
        indexes.index(b, start + IDLE * 2);
        assert_eq!(
            indexes
                .entries
                .lock()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            [b.to_path_buf()]
        );
        assert!(!Arc::ptr_eq(&first, &indexes.index(a, start + IDLE * 2)));
    }
}
