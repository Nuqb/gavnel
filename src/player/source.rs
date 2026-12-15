//! Keep filesystem access off the UI thread. Only the window owner touches the engine.
use super::*;
use anyhow::Context;
use crossbeam_channel::{Receiver, TryRecvError, bounded};

pub(super) struct Prepared {
    source: PathBuf,
    bookmarks: Vec<f64>,
    labels: crate::media::TrackLabels,
}

impl Prepared {
    fn read(path: &std::path::Path) -> Result<Self> {
        Ok(Self {
            source: std::fs::canonicalize(path).context("This clip is no longer available")?,
            bookmarks: crate::bookmarks::load(path)?,
            labels: crate::media::TrackLabels::load(path),
        })
    }
}

pub(super) fn prepare(path: PathBuf, ctx: egui::Context) -> Result<Receiver<Result<Prepared>>> {
    let (tx, rx) = bounded(1);
    std::thread::Builder::new()
        .name("player-source".into())
        .spawn(move || {
            // Closing or switching players drops this receiver, including stale results.
            if tx.send(Prepared::read(&path)).is_ok() {
                ctx.request_repaint();
            }
        })?;
    Ok(rx)
}

impl Player {
    pub(super) fn poll_open(&mut self) {
        let Some(rx) = &self.opening else { return };
        let result = match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("Clip loading stopped")),
            Ok(result) => result,
        };
        self.opening = None;
        if let Err(error) = result.and_then(|clip| self.set_source(clip)) {
            self.open_error = Some(crate::i18n::message(
                "Could not open the clip: {error}",
                &[("error", &format!("{error:#}"))],
            ));
        }
    }

    fn set_source(&mut self, clip: Prepared) -> Result<()> {
        let absolute = clip.source.to_string_lossy();
        let source = absolute.strip_prefix("\\\\?\\").unwrap_or(&absolute);
        unsafe { self.engine.SetSource(&BSTR::from(source))? };
        self.bookmarks = clip.bookmarks;
        self.pending_audio = Some(clip.labels);
        Ok(())
    }
}
