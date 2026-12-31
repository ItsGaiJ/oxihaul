//! Makes a video or its audio, which yt-dlp downloads.
//!
//! Everything unfinished is in one folder next to the final file. Cancelling
//! deletes the folder, so nothing can stay behind.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::thread;
use std::time::Duration;

use oxihaul_media::{Error as MediaError, Media, Order, Recipe, Step};
use tokio::time::sleep;

use super::{Ended, Job, Patience, blocking, disk_full};
use crate::segments::Saved;
use crate::store::Meta;
use crate::{Problem, State, http, names};

/// How often to look for a changed speed limit.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// How often a site may refuse a video in a row. Each time, yt-dlp asks the page
/// for a new link.
const MOST_REFUSALS: u32 = 3;
/// Connections, unless someone asks for more. yt-dlp doesn't use fewer by itself
/// when a site refuses them.
const MOST_FOR_MEDIA: u32 = 8;

impl Job {
    pub(super) async fn make(
        &mut self,
        recipe: Recipe,
        mut stopping: Pin<&mut impl Future<Output = Ended>>,
    ) -> Result<(), Ended> {
        let folder = match self.download.part_path() {
            Some(folder) => folder,
            None => self.begin_folder(&recipe).await?,
        };
        // Without the state, a file in there may be only half converted.
        let was_finished = self.download.state == State::Finishing;
        let file = match Media::finished(&folder, &recipe.extension).filter(|_| was_finished) {
            Some(file) => file,
            None if was_finished && self.was_already_moved() => {
                clear(folder).await;
                return Ok(());
            }
            None => {
                // Deleted by someone else, for example. Then it begins again.
                fs::create_dir_all(&folder).map_err(|error| Ended::file(&error))?;
                let received = AtomicU64::new(self.download.written);
                let result = self
                    .get(&recipe, &folder, &received, stopping.as_mut())
                    .await;
                // Only to show it later. yt-dlp looks at its own files.
                self.record(received.load(Relaxed)).await?;
                result?
            }
        };
        self.finish_media(&recipe, file).await?;
        clear(folder).await;
        Ok(())
    }

    async fn begin_folder(&mut self, recipe: &Recipe) -> Result<PathBuf, Ended> {
        let name = match &self.download.wanted_name {
            Some(name) => name.clone(),
            None => format!("video.{}", recipe.extension),
        };
        self.sort(&name).await?;
        let meta = Meta {
            size: recipe.size,
            resumable: true,
            ..Meta::default()
        };
        let ((), folder) = self
            .begin(name, meta, Vec::new(), |folder| fs::create_dir(folder))
            .await?;
        Ok(folder)
    }

    /// Whether a crash came after the file left the folder.
    fn was_already_moved(&self) -> bool {
        self.download
            .path()
            .and_then(|path| path.metadata().ok())
            .is_some_and(|file| file.is_file() && Some(file.len()) == self.download.size)
    }

    async fn record(&self, written: u64) -> Result<(), Ended> {
        let all = Saved {
            start: 0,
            end: None,
            written,
        };
        let store = &self.inner.store;
        store.save_progress(self.download.id, vec![all]).await?;
        Ok(())
    }

    /// The lower one of the two limits.
    fn speed_limit(&self) -> Option<u64> {
        let limits = [self.limiter.rate(), self.inner.limiter.rate()];
        limits.into_iter().flatten().min()
    }

    /// Lets yt-dlp work until the file is finished.
    async fn get(
        &mut self,
        recipe: &Recipe,
        folder: &Path,
        received: &AtomicU64,
        mut stopping: Pin<&mut impl Future<Output = Ended>>,
    ) -> Result<PathBuf, Ended> {
        let config = self.inner.config.clone();
        let url = http::parse_link(&self.download.url)?;
        let connections = self
            .most_connections(&url, config.connections.min(MOST_FOR_MEDIA))
            .await?;
        let mut patience = Patience {
            failures: 0,
            written: 0,
        };
        let mut refusals = 0;
        loop {
            self.set_state(State::Connecting).await?;
            let speed_limit = self.speed_limit();
            let order = Order {
                link: url.as_str(),
                referer: self.download.page_url.as_deref(),
                recipe,
                folder,
                connections: connections as u32,
                speed_limit,
                patience: config.read_timeout,
            };
            let finishing = AtomicBool::new(false);
            let show = |step| {
                self.progress.send_modify(|progress| {
                    // Why it had to be tried again.
                    progress.message = None;
                    match step {
                        Step::Received { bytes, size } => {
                            received.store(bytes, Relaxed);
                            progress.state = State::Downloading;
                            progress.received = bytes;
                            progress.size = size.or(progress.size);
                        }
                        Step::Finishing => {
                            finishing.store(true, Relaxed);
                            progress.state = State::Finishing;
                        }
                    }
                });
            };
            let new_limit = async {
                loop {
                    sleep(LOOK_EVERY).await;
                    // Joining and converting need no network.
                    if self.speed_limit() != speed_limit && !finishing.load(Relaxed) {
                        break;
                    }
                }
            };
            let result = tokio::select! {
                ended = stopping.as_mut() => return Err(ended),
                // yt-dlp can't change it while it runs, but it can continue.
                () = new_limit => continue,
                result = self.inner.media.download(order, show) => result,
            };
            let message = match result {
                Ok(file) => return Ok(file),
                Err(MediaError::Temporary(message)) => {
                    refusals = 0;
                    message
                }
                Err(error @ MediaError::Refused) => {
                    refusals += 1;
                    if refusals == MOST_REFUSALS {
                        return Err(Ended::failed(Problem::Server, error.to_string()));
                    }
                    error.to_string()
                }
                Err(MediaError::DiskFull) => {
                    return Err(Ended::Stopped(State::Paused, Some(disk_full())));
                }
                Err(error @ (MediaError::NoHelpers | MediaError::NoFfmpeg)) => {
                    return Err(Ended::failed(Problem::NoHelpers, error.to_string()));
                }
                Err(error) => return Err(Ended::failed(Problem::Server, error.to_string())),
            };
            let Some(delay) = patience.next(&config, Some(received.load(Relaxed))) else {
                return Err(Ended::failed(Problem::Network, message));
            };
            self.set_state(State::WaitingToRetry).await?;
            self.progress
                .send_modify(|progress| progress.state = State::WaitingToRetry);
            self.show_reason(&message);
            tokio::select! {
                ended = stopping.as_mut() => return Err(ended),
                () = sleep(delay) => {}
            }
        }
    }

    /// Moves the file out of the folder, under its final name.
    async fn finish_media(&mut self, recipe: &Recipe, file: PathBuf) -> Result<(), Ended> {
        let made = file.clone();
        let size = blocking(move || {
            let open = File::options().read(true).write(true).open(&made)?;
            open.sync_all()?;
            if let Err(error) = oxihaul_platform::mark_downloaded(&made) {
                tracing::warn!(%error, "the file can't be marked as downloaded");
            }
            Ok(open.metadata()?.len())
        })
        .await
        .map_err(|error| Ended::file(&error))?;

        // Audio can turn out to be of another type than the site suggested.
        let extension = file.extension().and_then(|kind| kind.to_str());
        if let (Some(extension), Some(name)) = (extension, &self.download.file_name)
            && Path::new(name)
                .extension()
                .is_none_or(|kind| kind != extension)
        {
            let old = format!(".{}", recipe.extension);
            let stem = name.strip_suffix(&old).unwrap_or(name);
            let name = names::sanitize(&format!("{stem}.{extension}"));
            let store = &self.inner.store;
            store.set_file_name(self.download.id, name.clone()).await?;
            self.progress
                .send_modify(|progress| progress.file_name = Some(name.clone()));
            self.download.file_name = Some(name);
        }
        self.record(size).await?;
        self.inner.store.set_size(self.download.id, size).await?;
        self.download.size = Some(size);
        self.set_state(State::Finishing).await?;
        self.progress.send_modify(|progress| {
            progress.state = State::Finishing;
            progress.received = size;
            progress.size = Some(size);
        });
        self.rename(&file).await
    }
}

/// The video itself is finished, so a folder that stays isn't a failure.
async fn clear(folder: PathBuf) {
    if let Err(error) = delete_folder(folder).await {
        tracing::warn!(%error, "the folder of a finished video is still there");
    }
}

/// Deletes the folder of an unfinished video. On Windows, a program that was
/// just stopped can hold on to its files for a moment.
pub async fn delete_folder(folder: PathBuf) -> io::Result<()> {
    blocking(move || {
        for _ in 0..50 {
            match fs::remove_dir_all(&folder) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(_) => thread::sleep(Duration::from_millis(100)),
                Ok(()) => return Ok(()),
            }
        }
        fs::remove_dir_all(&folder)
    })
    .await
}
