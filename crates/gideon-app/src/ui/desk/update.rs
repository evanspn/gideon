//! Downloading a desktop update, as a sheet.
//!
//! On a Kobo layout the .dmg download blocks with a status screen. In the
//! desktop window, Download in the update alert keeps that alert on top and
//! turns it into a progress sheet: the gateway's job runs on its own
//! thread, the sheet shows a bar (filled to the share received when the
//! server said the size, else a sliding segment) and the bytes so far, and
//! its one button is Cancel (Esc, ⌘. and ⌘W too), which stops the download
//! and closes the sheet. When the job ends, the flow is the Kobo's: the
//! prompt goes and a message says what happened, an alert sheet of its own.

use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gideon_sources::Transfer;

use super::*;

/// How often the event loop looks at a running download.
pub(in crate::ui) const TICK: Duration = Duration::from_millis(100);
/// The quickest a determinate bar repaints.
const PAINT_EVERY: Duration = Duration::from_millis(200);
/// How long each step of the indeterminate bar's slide shows: longer than a
/// scripted run's settle time, so `wait-frame` still finds a quiet screen.
const STEP_EVERY: Duration = Duration::from_millis(400);
/// Steps for the indeterminate segment to cross the bar once.
pub(in crate::ui) const STEPS: u32 = 10;

/// A download the update sheet is showing.
pub(in crate::ui) struct UpdateDownload {
    pub transfer: Arc<Transfer>,
    rx: mpsc::Receiver<Result<(String, PathBuf)>>,
    /// The indeterminate segment's step.
    pub step: u32,
    painted: Instant,
    /// What the sheet last showed (the bar's share in thousandths, and the
    /// line under it).
    shown: (Option<u32>, String),
}

/// How far along a download is: thousandths when the size is known.
pub(in crate::ui) fn share(received: u64, total: Option<u64>) -> Option<u32> {
    total.map(|t| (received.saturating_mul(1000) / t.max(1)).min(1000) as u32)
}

/// A byte count as the Finder says it (decimal units).
fn size(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else {
        format!("{} KB", bytes.div_ceil(1000))
    }
}

/// The line under the bar.
pub(in crate::ui) fn progress_line(received: u64, total: Option<u64>) -> String {
    match total {
        _ if received == 0 => "Starting the download\u{2026}".to_string(),
        Some(t) => format!("{} of {}", size(received), size(t)),
        None => format!("{} downloaded", size(received)),
    }
}

/// The sheet's title: the release the prompt offered.
pub(in crate::ui) fn download_title(prompt: &str) -> String {
    let first = prompt.lines().next().unwrap_or(prompt);
    match first.strip_suffix(" is available.") {
        Some(release) => format!("Downloading {release}\u{2026}"),
        None => "Downloading the update\u{2026}".to_string(),
    }
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// Download pressed in the update alert: start the gateway's job on its
    /// own thread; the alert becomes its progress sheet.
    pub(in crate::ui) fn desk_start_update_download(&mut self) -> Result<Flow> {
        let job = self.gateway.dmg_update_job();
        let transfer = Arc::new(Transfer::new());
        let (tx, rx) = mpsc::channel();
        let shared = Arc::clone(&transfer);
        std::thread::Builder::new()
            .name("gideon-update".into())
            .spawn(move || {
                // The sheet may be gone (cancelled): nobody to tell.
                let _ = tx.send(job(&shared));
            })
            .context("couldn't start the download")?;
        if let Some(desk) = self.desk.as_mut() {
            desk.hover = None;
            desk.update = Some(UpdateDownload {
                transfer,
                rx,
                step: 0,
                painted: Instant::now(),
                shown: (None, progress_line(0, None)),
            });
        }
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }

    /// A download is running (the event loop ticks while it does).
    pub(in crate::ui) fn desk_update_running(&self) -> bool {
        self.desk.as_ref().is_some_and(|d| d.update.is_some())
    }

    /// The running download's progress: bytes so far and the whole size.
    pub(in crate::ui) fn desk_update_progress(&self) -> Option<(u64, Option<u64>)> {
        let update = self.desk.as_ref()?.update.as_ref()?;
        Some(update.transfer.progress())
    }

    /// The sheet is showing a download (the update alert on top while one
    /// runs).
    pub(in crate::ui) fn desk_update_sheet(&self) -> bool {
        self.desk_update_running() && matches!(self.stack.last(), Some(Screen::UpdatePrompt { .. }))
    }

    /// One look at the running download: when it has ended, the Kobo's
    /// flow (the prompt goes, a message says how it went); else the sheet
    /// repaints when what it shows has moved.
    pub(in crate::ui) fn desk_update_tick(&mut self) -> Result<()> {
        let Some(update) = self.desk.as_mut().and_then(|d| d.update.as_mut()) else {
            return Ok(());
        };
        let ended = match update.rx.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err(anyhow::anyhow!("the download stopped unexpectedly")))
            }
        };
        if let Some(result) = ended {
            if let Some(desk) = self.desk.as_mut() {
                desk.update = None;
                desk.hover = None;
            }
            return self.finish_dmg_download(result);
        }
        let (received, total) = update.transfer.progress();
        let now = (share(received, total), progress_line(received, total));
        let since = update.painted.elapsed();
        let repaint = if now.0.is_some() {
            now != update.shown && since >= PAINT_EVERY
        } else if since >= STEP_EVERY {
            update.step = (update.step + 1) % STEPS;
            true
        } else {
            false
        };
        if !repaint {
            return Ok(());
        }
        update.shown = now;
        update.painted = Instant::now();
        self.render_current(RefreshMode::Partial)
    }

    /// Cancel in the progress sheet: stop the download and close the sheet,
    /// back to the window (no Forward into it, as any alert).
    pub(in crate::ui) fn desk_cancel_update(&mut self) -> Result<Flow> {
        if let Some(update) = self.desk.as_mut().and_then(|d| d.update.take()) {
            update.transfer.cancel();
        }
        if let Some(desk) = self.desk.as_mut() {
            desk.hover = None;
        }
        if matches!(self.stack.last(), Some(Screen::UpdatePrompt { .. })) {
            return self.pop();
        }
        self.render_current(RefreshMode::Partial)?;
        Ok(Flow::Continue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_under_the_bar() {
        assert_eq!(progress_line(0, Some(10)), "Starting the download\u{2026}");
        assert_eq!(
            progress_line(12_400_000, Some(38_000_000)),
            "12.4 MB of 38.0 MB"
        );
        assert_eq!(progress_line(640_000, None), "640 KB downloaded");
        assert_eq!(share(250, Some(1000)), Some(250));
        assert_eq!(share(2000, Some(1000)), Some(1000));
        assert_eq!(share(5, None), None);
        assert_eq!(
            download_title("gideon v9.9.9 is available.\nClick to Download."),
            "Downloading gideon v9.9.9\u{2026}"
        );
    }
}
