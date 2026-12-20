//! The MyAnimeList metadata thread.
//!
//! Metadata (score, status, genres) is a nicety on top of a download that has
//! already landed, so the lookup must never stand in front of the user's
//! requested work. It used to run inline on whichever thread recorded the
//! chapter. On the pre-download worker that meant a series' first chapter
//! of a "Download from here…" batch was followed by a MyAnimeList request
//! before the next chapter could start, and on a network where api.jikan.moe
//! is unreachable that held the batch for about a minute and a half.
//!
//! [`MetadataQueue`] hands lookups to a single idle-priority thread of their
//! own instead. Downloads only enqueue and move on. The behaviour is
//! otherwise unchanged: the same cache in the series index and the same
//! once-per-title-per-run gating, both in [`crate::manga`].

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use gideon_sources::Fetcher;

/// One unit of metadata work. Carries its library because the active profile
/// (and so the library directory) can change while the job waits.
enum MetadataJob {
    /// Look up one series after one of its chapters was recorded.
    Series {
        library: PathBuf,
        series_dir: String,
    },
    /// Fill in series the library already holds, at most `limit` of them.
    Backfill {
        library: PathBuf,
        series: Vec<(String, String)>,
        limit: usize,
    },
}

/// Handle to the metadata thread. Cheap to clone and `Send`, so the
/// pre-download worker holds one too. The [`Default`] handle has no thread
/// and drops every request: that is what a gateway without a
/// [`metadata fetcher`](super::gateway::SourceGateway::metadata_fetcher) gets,
/// so no test reaches the real network.
#[derive(Clone, Default)]
pub(super) struct MetadataQueue {
    tx: Option<mpsc::Sender<MetadataJob>>,
}

impl MetadataQueue {
    /// Start the metadata thread over `fetcher`, writing results under
    /// `index_guard` (the lock every chapter download records itself under).
    /// With no fetcher, returns the inert handle. The thread ends when the
    /// last handle is dropped.
    pub(super) fn spawn(
        fetcher: Option<Box<dyn Fetcher + Send>>,
        index_guard: Arc<Mutex<()>>,
    ) -> Self {
        let Some(fetcher) = fetcher else {
            return Self::default();
        };
        let (tx, rx) = mpsc::channel::<MetadataJob>();
        let spawned = std::thread::Builder::new()
            .name("gideon-metadata".into())
            .spawn(move || {
                // Lowest priority: this must never take CPU or I/O from the
                // reader or from a chapter download.
                gideon_device::power::lower_current_thread_to_idle();
                for job in rx {
                    // A local sysfs read: with the radio down there is
                    // nothing to look up.
                    if !gideon_device::network::is_online() {
                        continue;
                    }
                    match job {
                        MetadataJob::Series {
                            library,
                            series_dir,
                        } => crate::manga::cache_series_metadata_locked(
                            &library,
                            &series_dir,
                            fetcher.as_ref(),
                            &index_guard,
                        ),
                        MetadataJob::Backfill {
                            library,
                            series,
                            limit,
                        } => {
                            crate::manga::backfill_series_metadata_locked(
                                &library,
                                &series,
                                limit,
                                fetcher.as_ref(),
                                &index_guard,
                            );
                        }
                    }
                }
            });
        match spawned {
            Ok(_) => Self { tx: Some(tx) },
            Err(e) => {
                eprintln!("gideon: no metadata thread: {e}");
                Self::default()
            }
        }
    }

    /// Ask for `series_dir`'s metadata. Returns at once; a no-op when the
    /// series already has fresh metadata or was already tried this run.
    pub(super) fn request_series(&self, library: &Path, series_dir: &str) {
        self.send(MetadataJob::Series {
            library: library.to_path_buf(),
            series_dir: series_dir.to_string(),
        });
    }

    /// Ask for up to `limit` of `series` (directory, display title) to be
    /// filled in. Returns at once.
    pub(super) fn request_backfill(
        &self,
        library: &Path,
        series: Vec<(String, String)>,
        limit: usize,
    ) {
        self.send(MetadataJob::Backfill {
            library: library.to_path_buf(),
            series,
            limit,
        });
    }

    fn send(&self, job: MetadataJob) {
        if let Some(tx) = &self.tx {
            // Fails only if the thread is gone; metadata is best-effort.
            let _ = tx.send(job);
        }
    }
}
