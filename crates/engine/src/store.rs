//! The database. One thread does all the work, so writes never overlap.
//!
//! Other processes may have the same database open. SQLite makes them wait for
//! each other.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, ErrorCode, OptionalExtension, Row, TransactionBehavior, params};
use tokio::sync::oneshot;

use crate::http::{Visitor, parse_link};
use crate::names::fold;
use crate::segments::Saved;
use crate::{
    Appearance, Category, Download, Error, Id, NewDownload, Place, Problem, Settings, SiteRule,
    Sort, State,
};

/// How long to wait for other processes that use the database.
const LONGEST_WAIT: Duration = Duration::from_secs(10);

/// Each one brings the database to the next version, starting from an empty one.
/// Add another when a table changes, and never edit those that were released.
const MIGRATIONS: [&str; 5] = [VERSION_1, VERSION_2, VERSION_3, VERSION_4, VERSION_5];
const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// How to make the file, for a video or its audio.
const VERSION_5: &str = "ALTER TABLE downloads ADD COLUMN media TEXT;";

/// The queue, where lower turns come first, and the first categories.
const VERSION_4: &str = "
ALTER TABLE downloads ADD COLUMN turn INTEGER;
ALTER TABLE downloads ADD COLUMN sort INTEGER NOT NULL DEFAULT 0;
INSERT OR IGNORE INTO categories (name, extensions) VALUES
    ('Video', 'mp4 mkv webm avi mov wmv flv m4v mpg mpeg ts m2ts 3gp ogv'),
    ('Audio', 'mp3 m4a flac wav ogg opus aac wma aiff mid'),
    ('Images', 'jpg jpeg png gif webp bmp svg tif tiff heic avif psd ico'),
    ('Documents', 'pdf doc docx xls xlsx ppt pptx odt ods odp rtf txt md csv epub mobi'),
    ('Archives', 'zip rar 7z tar gz tgz bz2 xz zst cab lz iso img'),
    ('Programs', 'exe msi msix appx apk dmg pkg deb rpm appimage jar');
";

/// Where a file goes once it is finished, if that was chosen after it began.
const VERSION_3: &str = "ALTER TABLE downloads ADD COLUMN move_to TEXT;";

/// How the browser introduced itself, for downloads that came from one.
const VERSION_2: &str = "
ALTER TABLE downloads ADD COLUMN user_agent TEXT;
ALTER TABLE downloads ADD COLUMN cookies TEXT;
";

const VERSION_1: &str = "
CREATE TABLE categories (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    folder TEXT,
    extensions TEXT NOT NULL DEFAULT ''
) STRICT;

CREATE TABLE downloads (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    url TEXT NOT NULL,
    page_url TEXT,
    folder TEXT NOT NULL,
    wanted_name TEXT,
    file_name TEXT,
    part_name TEXT,
    size INTEGER,
    etag TEXT,
    last_modified TEXT,
    resumable INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL DEFAULT 'queued',
    problem TEXT,
    message TEXT,
    warning TEXT,
    checksum TEXT,
    speed_limit INTEGER,
    connections INTEGER,
    pause_requested INTEGER NOT NULL DEFAULT 0,
    category_id INTEGER REFERENCES categories(id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    finished_at INTEGER
) STRICT;

CREATE TABLE segments (
    download_id INTEGER NOT NULL REFERENCES downloads(id) ON DELETE CASCADE,
    start INTEGER NOT NULL,
    end INTEGER,
    written INTEGER NOT NULL,
    PRIMARY KEY (download_id, start)
) STRICT, WITHOUT ROWID;

CREATE TABLE site_rules (
    site TEXT PRIMARY KEY,
    max_connections INTEGER,
    never_catch INTEGER NOT NULL DEFAULT 0
) STRICT, WITHOUT ROWID;

CREATE TABLE settings (
    name TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT, WITHOUT ROWID;
";

/// Names in the settings table.
const FOLDER: &str = "folder";
const START_WITHOUT_ASKING: &str = "start_without_asking";
const APPEARANCE: &str = "appearance";
const LANGUAGE: &str = "language";
const AT_ONCE: &str = "at_once";
const CONNECTIONS: &str = "connections";
const SPEED_LIMIT: &str = "speed_limit";
const LEFT_TYPES: &str = "left_types";
const COUNT_LINKS: &str = "count_links";
const HOTKEY: &str = "hotkey";
const WINDOW: &str = "window";

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

#[derive(Debug)]
pub struct Store {
    jobs: Option<mpsc::Sender<Job>>,
    thread: Option<thread::JoinHandle<()>>,
}

/// What the server said about a file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    pub size: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub resumable: bool,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, Error> {
        let mut db = Connection::open(path)?;
        prepare(&mut db)?;
        let (jobs, waiting) = mpsc::channel::<Job>();
        let thread = thread::Builder::new()
            .name("database".into())
            .spawn(move || {
                for job in waiting {
                    job(&mut db);
                }
            })?;
        Ok(Self {
            jobs: Some(jobs),
            thread: Some(thread),
        })
    }

    async fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, Error> {
        let (reply, answer) = oneshot::channel();
        let job: Job = Box::new(move |db| {
            // Nobody is listening if the caller was cancelled.
            let _ = reply.send(job(db));
        });
        let jobs = self.jobs.as_ref().ok_or(Error::DatabaseStopped)?;
        jobs.send(job).map_err(|_| Error::DatabaseStopped)?;
        Ok(answer.await.map_err(|_| Error::DatabaseStopped)??)
    }

    pub async fn add(&self, new: NewDownload) -> Result<Id, Error> {
        let folder = new.folder.to_str().ok_or(Error::BadFolder)?.to_owned();
        let media = new
            .media
            .and_then(|recipe| serde_json::to_string(&recipe).ok());
        self.run(move |db| {
            db.execute(
                "INSERT INTO downloads
                 (url, page_url, folder, wanted_name, checksum, speed_limit, connections, created_at,
                  user_agent, cookies, category_id, sort, media)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    new.url,
                    new.page_url,
                    folder,
                    new.file_name,
                    new.checksum.map(|checksum| checksum.to_string()),
                    new.speed_limit.map(signed),
                    new.connections,
                    now(),
                    new.user_agent,
                    new.cookies.map(|cookies| cookies.0),
                    new.category,
                    match new.sort {
                        Sort::Off => 0,
                        Sort::Category => 1,
                        Sort::Folder => 2,
                    },
                    media,
                ],
            )?;
            Ok(db.last_insert_rowid())
        })
        .await
    }

    pub async fn get(&self, id: Id) -> Result<Download, Error> {
        self.run(move |db| {
            db.query_row(&select("WHERE id = ?1"), [id], read)
                .optional()
        })
        .await?
        .ok_or(Error::NoSuchDownload(id))
    }

    /// Who to be when asking for this download. Kept apart from [`Self::get`],
    /// so cookies don't travel through the rest of the app.
    pub async fn visitor(&self, id: Id) -> Result<Visitor, Error> {
        type Found = (String, Option<String>, Option<String>);
        let found: Option<Found> = self
            .run(move |db| {
                db.query_row(
                    "SELECT url, user_agent, cookies FROM downloads WHERE id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
            })
            .await?;
        let (url, user_agent, cookies) = found.ok_or(Error::NoSuchDownload(id))?;
        Visitor::new(
            &parse_link(&url)?,
            user_agent.as_deref(),
            cookies.as_deref(),
        )
    }

    pub async fn list(&self) -> Result<Vec<Download>, Error> {
        self.run(|db| {
            db.prepare(&select("ORDER BY id"))?
                .query_map([], read)?
                .collect()
        })
        .await
    }

    pub async fn segments(&self, id: Id) -> Result<Vec<Saved>, Error> {
        self.run(move |db| {
            db.prepare(
                "SELECT start, end, written FROM segments WHERE download_id = ?1 ORDER BY start",
            )?
            .query_map([id], |row| {
                Ok(Saved {
                    start: unsigned(row.get(0)?),
                    end: row.get::<_, Option<i64>>(1)?.map(unsigned),
                    written: unsigned(row.get(2)?),
                })
            })?
            .collect()
        })
        .await
    }

    pub async fn set_state(
        &self,
        id: Id,
        state: State,
        problem: Option<(Problem, String)>,
    ) -> Result<(), Error> {
        let (problem, message) = problem.unzip();
        let finished = (state == State::Done).then(now);
        self.run(move |db| {
            // States that pass by themselves aren't worth waiting for the disk.
            // A power cut may undo them, but not mix up the order of changes.
            let passing = state.is_active() && state != State::Finishing;
            let level = if passing { "NORMAL" } else { "FULL" };
            db.pragma_update(None, "synchronous", level)?;
            db.execute(
                "UPDATE downloads SET state = ?2, problem = ?3, message = ?4,
                 finished_at = ?5 WHERE id = ?1",
                params![
                    id,
                    state.as_str(),
                    problem.map(Problem::as_str),
                    message,
                    finished
                ],
            )?;
            db.pragma_update(None, "synchronous", "FULL")?;
            if state == State::Done {
                forget_cookies(db, id)?;
            }
            Ok(())
        })
        .await
    }

    /// Puts downloads at the end of the queue, or before all others. Leaves out
    /// those that are finished. One that a crash stopped in its last step keeps
    /// that state, because its file may already have its final name.
    pub async fn queue(&self, ids: Vec<Id>, first: bool) -> Result<(), Error> {
        self.run(move |db| {
            let change = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let ends = "SELECT COALESCE(MIN(turn), 0), COALESCE(MAX(turn), 0) FROM downloads";
            let (lowest, highest): (i64, i64) =
                change.query_row(ends, [], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let count = i64::try_from(ids.len()).unwrap_or(0);
            let start = if first { lowest - count } else { highest + 1 };
            for (id, turn) in ids.into_iter().zip(start..) {
                change.execute(
                    "UPDATE downloads SET problem = NULL, message = NULL, turn = ?2,
                     state = CASE state WHEN 'finishing' THEN state ELSE 'queued' END
                     WHERE id = ?1 AND state <> 'done'",
                    [id, turn],
                )?;
            }
            change.commit()
        })
        .await
    }

    /// The download whose turn it is.
    pub async fn next_in_queue(&self) -> Result<Option<Id>, Error> {
        self.run(|db| {
            db.query_row(
                "SELECT id FROM downloads WHERE turn IS NOT NULL ORDER BY turn, id LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
        })
        .await
    }

    /// Takes a download out of the queue because it starts now. After a crash,
    /// it counts as interrupted instead of being forgotten.
    pub async fn take_turn(&self, id: Id) -> Result<(), Error> {
        self.run(move |db| {
            db.execute(
                "UPDATE downloads SET turn = NULL,
                 state = CASE state WHEN 'finishing' THEN state ELSE 'connecting' END
                 WHERE id = ?1 AND turn IS NOT NULL",
                [id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn leave_queue(&self, id: Id) -> Result<(), Error> {
        self.run(move |db| {
            db.execute(
                "UPDATE downloads SET turn = NULL WHERE id = ?1 AND turn IS NOT NULL",
                [id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn pause_queue(&self) -> Result<(), Error> {
        self.run(|db| {
            db.execute(
                "UPDATE downloads SET turn = NULL,
                 state = CASE state WHEN 'finishing' THEN state ELSE 'paused' END
                 WHERE turn IS NOT NULL",
                [],
            )?;
            Ok(())
        })
        .await
    }

    /// Records the category and the folder that were found for a new download.
    pub async fn sorted(&self, id: Id, category: Option<Id>, folder: PathBuf) -> Result<(), Error> {
        let folder = folder.to_str().ok_or(Error::BadFolder)?.to_owned();
        self.run(move |db| {
            // The category may have been removed just now.
            db.execute(
                "UPDATE downloads SET folder = ?3, sort = 0,
                 category_id = (SELECT id FROM categories WHERE id = ?2) WHERE id = ?1",
                params![id, category, folder],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn set_category(&self, id: Id, category: Option<Id>) -> Result<(), Error> {
        self.run(move |db| {
            db.execute(
                "UPDATE downloads SET
                 category_id = (SELECT id FROM categories WHERE id = ?2) WHERE id = ?1",
                params![id, category],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn categories(&self) -> Result<Vec<Category>, Error> {
        self.run(|db| {
            db.prepare("SELECT id, name, folder, extensions FROM categories ORDER BY id")?
                .query_map([], |row| {
                    Ok(Category {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        folder: row.get::<_, Option<String>>(2)?.map(PathBuf::from),
                        extensions: row.get(3)?,
                    })
                })?
                .collect()
        })
        .await
    }

    /// Adds a category, or changes the one with the same number. Fails if
    /// another one has the name.
    pub async fn save_category(&self, category: Category) -> Result<Id, Error> {
        let folder = match category.folder {
            Some(folder) => Some(folder.to_str().ok_or(Error::BadFolder)?.to_owned()),
            None => None,
        };
        let id = Some(category.id).filter(|id| *id != 0);
        self.run(move |db| {
            let change = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let others: Vec<String> = change
                .prepare("SELECT name FROM categories WHERE id IS NOT ?1")?
                .query_map([id], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            if others.iter().any(|name| fold(name) == fold(&category.name)) {
                return Ok(None);
            }
            change.execute(
                "INSERT INTO categories (id, name, folder, extensions) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (id) DO UPDATE SET name = ?2, folder = ?3, extensions = ?4",
                params![id, category.name, folder, category.extensions],
            )?;
            let id = id.unwrap_or_else(|| change.last_insert_rowid());
            change.commit()?;
            Ok(Some(id))
        })
        .await?
        .ok_or(Error::NameTaken)
    }

    pub async fn remove_category(&self, id: Id) -> Result<(), Error> {
        self.run(move |db| {
            db.execute("DELETE FROM categories WHERE id = ?1", [id])?;
            Ok(())
        })
        .await
    }

    /// Stores what the server said and reserves the name for this download.
    /// Returns false if another unfinished download has the name.
    pub async fn begin(
        &self,
        id: Id,
        folder: PathBuf,
        file_name: String,
        meta: Meta,
        segments: Vec<Saved>,
    ) -> Result<bool, Error> {
        let folder = folder.to_str().ok_or(Error::BadFolder)?.to_owned();
        self.run(move |db| {
            let change = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let part_name = format!("{file_name}.part");
            let taken: Vec<String> = change
                .prepare(
                    "SELECT part_name FROM downloads
                     WHERE id <> ?1 AND folder = ?2 AND part_name IS NOT NULL AND state <> 'done'",
                )?
                .query_map(params![id, folder], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            if taken.iter().any(|name| fold(name) == fold(&part_name)) {
                return Ok(false);
            }
            change.execute(
                "UPDATE downloads SET file_name = ?2, part_name = ?3, size = ?4, etag = ?5,
                 last_modified = ?6, resumable = ?7, warning = NULL WHERE id = ?1",
                params![
                    id,
                    file_name,
                    part_name,
                    meta.size.map(signed),
                    meta.etag,
                    meta.last_modified,
                    meta.resumable,
                ],
            )?;
            write_segments(&change, id, &segments)?;
            change.commit()?;
            Ok(true)
        })
        .await
    }

    /// Records progress. Only call this for bytes already flushed to disk.
    pub async fn save_progress(&self, id: Id, segments: Vec<Saved>) -> Result<(), Error> {
        self.run(move |db| {
            let change = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            write_segments(&change, id, &segments)?;
            change.commit()
        })
        .await
    }

    pub async fn set_size(&self, id: Id, size: u64) -> Result<(), Error> {
        self.run(move |db| {
            db.execute(
                "UPDATE downloads SET size = ?2 WHERE id = ?1",
                params![id, signed(size)],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn set_file_name(&self, id: Id, name: String) -> Result<(), Error> {
        self.run(move |db| {
            db.execute(
                "UPDATE downloads SET file_name = ?2 WHERE id = ?1",
                params![id, name],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn set_warning(&self, id: Id, warning: String) -> Result<(), Error> {
        self.run(move |db| {
            db.execute(
                "UPDATE downloads SET warning = ?2 WHERE id = ?1",
                params![id, warning],
            )?;
            Ok(())
        })
        .await
    }

    /// Changes the folder of a download that has no file yet. Its type no longer
    /// decides that.
    pub async fn set_folder(&self, id: Id, folder: PathBuf) -> Result<(), Error> {
        let folder = folder.to_str().ok_or(Error::BadFolder)?.to_owned();
        self.run(move |db| {
            db.execute(
                "UPDATE downloads SET folder = ?2, move_to = NULL,
                 sort = CASE sort WHEN 2 THEN 1 ELSE sort END WHERE id = ?1",
                params![id, folder],
            )?;
            Ok(())
        })
        .await
    }

    /// Chooses where the file goes once it is finished.
    pub async fn set_move_to(&self, id: Id, folder: PathBuf) -> Result<(), Error> {
        let folder = folder.to_str().ok_or(Error::BadFolder)?.to_owned();
        let changed = self
            .run(move |db| {
                db.execute(
                    "UPDATE downloads SET move_to = ?2 WHERE id = ?1",
                    params![id, folder],
                )
            })
            .await?;
        if changed == 0 {
            return Err(Error::NoSuchDownload(id));
        }
        Ok(())
    }

    /// Records where a finished file is now.
    pub async fn moved(&self, id: Id, folder: PathBuf, name: String) -> Result<(), Error> {
        let folder = folder.to_str().ok_or(Error::BadFolder)?.to_owned();
        self.run(move |db| {
            // Another folder may have been chosen in the meantime.
            db.execute(
                "UPDATE downloads SET folder = ?2, file_name = ?3,
                 move_to = NULLIF(move_to, ?2) WHERE id = ?1",
                params![id, folder, name],
            )?;
            Ok(())
        })
        .await
    }

    /// Records that a finished file had to stay where it is.
    pub async fn not_moved(&self, id: Id, folder: PathBuf, warning: String) -> Result<(), Error> {
        let folder = folder.to_str().ok_or(Error::BadFolder)?.to_owned();
        self.run(move |db| {
            db.execute(
                "UPDATE downloads SET warning = ?3, move_to = NULLIF(move_to, ?2) WHERE id = ?1",
                params![id, folder, warning],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn set_url(&self, id: Id, url: String, keep_cookies: bool) -> Result<(), Error> {
        self.run(move |db| {
            if !keep_cookies {
                forget_cookies(db, id)?;
            }
            db.execute(
                "UPDATE downloads SET url = ?2 WHERE id = ?1",
                params![id, url],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn set_speed_limit(&self, id: Id, limit: Option<u64>) -> Result<(), Error> {
        self.run(move |db| {
            db.execute(
                "UPDATE downloads SET speed_limit = ?2 WHERE id = ?1",
                params![id, limit.map(signed)],
            )?;
            Ok(())
        })
        .await
    }

    /// Forgets all progress and everything the server said.
    pub async fn reset(&self, id: Id) -> Result<(), Error> {
        self.run(move |db| {
            let change = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            change.execute("DELETE FROM segments WHERE download_id = ?1", [id])?;
            change.execute(
                "UPDATE downloads SET file_name = NULL, part_name = NULL, size = NULL,
                 etag = NULL, last_modified = NULL, resumable = 0, state = 'queued',
                 problem = NULL, message = NULL, warning = NULL WHERE id = ?1",
                [id],
            )?;
            change.commit()
        })
        .await
    }

    /// Forgets a file that couldn't be made, but not its name and size.
    pub async fn forget_part(&self, id: Id) -> Result<(), Error> {
        self.run(move |db| {
            let change = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            change.execute("DELETE FROM segments WHERE download_id = ?1", [id])?;
            change.execute(
                "UPDATE downloads SET part_name = NULL, resumable = 0 WHERE id = ?1",
                [id],
            )?;
            change.commit()
        })
        .await
    }

    pub async fn delete(&self, id: Id) -> Result<(), Error> {
        self.run(move |db| {
            forget_cookies(db, id)?;
            db.execute("DELETE FROM downloads WHERE id = ?1", [id])?;
            Ok(())
        })
        .await
    }

    /// Asks whichever process runs the download to pause it, or takes that back.
    pub async fn request_pause(&self, id: Id, wanted: bool) -> Result<(), Error> {
        self.run(move |db| {
            db.execute(
                "UPDATE downloads SET pause_requested = ?2 WHERE id = ?1",
                params![id, wanted],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn pause_requested(&self, id: Id) -> Result<bool, Error> {
        self.run(move |db| {
            db.query_row(
                "SELECT pause_requested FROM downloads WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()
        })
        .await
        .map(Option::unwrap_or_default)
    }

    pub async fn site_rules(&self) -> Result<Vec<SiteRule>, Error> {
        self.run(|db| {
            db.prepare("SELECT site, max_connections, never_catch FROM site_rules ORDER BY site")?
                .query_map([], |row| {
                    Ok(SiteRule {
                        site: row.get(0)?,
                        connections: row.get(1)?,
                        never_catch: row.get(2)?,
                    })
                })?
                .collect()
        })
        .await
    }

    /// Replaces the rule for a site, if there is one.
    pub async fn save_site_rule(&self, rule: SiteRule) -> Result<(), Error> {
        self.run(move |db| {
            db.execute(
                "INSERT INTO site_rules (site, max_connections, never_catch) VALUES (?1, ?2, ?3)
                 ON CONFLICT (site) DO UPDATE SET max_connections = ?2, never_catch = ?3",
                params![rule.site, rule.connections, rule.never_catch],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn remove_site_rule(&self, site: String) -> Result<(), Error> {
        self.run(move |db| {
            db.execute("DELETE FROM site_rules WHERE site = ?1", [site])?;
            Ok(())
        })
        .await
    }

    pub async fn settings(&self) -> Result<Settings, Error> {
        self.run(|db| {
            let mut settings = Settings::default();
            let mut query = db.prepare("SELECT name, value FROM settings")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let value: String = row.get(1)?;
                match row.get_ref(0)?.as_str()? {
                    FOLDER => settings.folder = Some(value.into()),
                    START_WITHOUT_ASKING => settings.start_without_asking = value == "1",
                    APPEARANCE => {
                        settings.appearance = Appearance::parse(&value).unwrap_or_default();
                    }
                    LANGUAGE => settings.language = Some(value),
                    AT_ONCE => settings.at_once = value.parse().unwrap_or(settings.at_once),
                    CONNECTIONS => settings.connections = value.parse().ok(),
                    SPEED_LIMIT => settings.speed_limit = value.parse().ok(),
                    LEFT_TYPES => settings.left_types = value,
                    COUNT_LINKS => settings.count_links = value == "1",
                    HOTKEY => settings.hotkey = value == "1",
                    WINDOW => settings.window = read_place(&value),
                    // From a newer version.
                    _ => {}
                }
            }
            Ok(settings)
        })
        .await
    }

    pub async fn save_settings(&self, settings: Settings) -> Result<(), Error> {
        let folder = match settings.folder {
            Some(folder) => Some(folder.to_str().ok_or(Error::BadFolder)?.to_owned()),
            None => None,
        };
        let yes = |on: bool| on.then(|| "1".to_owned());
        let appearance = Some(settings.appearance)
            .filter(|chosen| *chosen != Appearance::default())
            .map(|chosen| chosen.as_str().to_owned());
        let usual = Settings::default();
        let at_once = Some(settings.at_once).filter(|count| *count != usual.at_once);
        let window = settings
            .window
            .map(|at| format!("{} {} {} {}", at.x, at.y, at.width, at.height));
        self.run(move |db| {
            let change = db.transaction()?;
            for (name, value) in [
                (FOLDER, folder),
                (START_WITHOUT_ASKING, yes(settings.start_without_asking)),
                (COUNT_LINKS, yes(settings.count_links)),
                (HOTKEY, yes(settings.hotkey)),
                (APPEARANCE, appearance),
                (LANGUAGE, settings.language),
                (AT_ONCE, at_once.map(|count| count.to_string())),
                (
                    CONNECTIONS,
                    settings.connections.map(|most| most.to_string()),
                ),
                (
                    SPEED_LIMIT,
                    settings.speed_limit.map(|speed| speed.to_string()),
                ),
                (
                    LEFT_TYPES,
                    Some(settings.left_types).filter(|types| !types.is_empty()),
                ),
                (WINDOW, window),
            ] {
                match value {
                    Some(value) => change.execute(
                        "INSERT INTO settings (name, value) VALUES (?1, ?2)
                         ON CONFLICT (name) DO UPDATE SET value = ?2",
                        [name, &value],
                    )?,
                    None => change.execute("DELETE FROM settings WHERE name = ?1", [name])?,
                };
            }
            change.commit()
        })
        .await
    }
}

/// Reads a window's place, as `save_settings` writes it.
fn read_place(text: &str) -> Option<Place> {
    let mut numbers = text.split(' ');
    let place = Place {
        x: numbers.next()?.parse().ok()?,
        y: numbers.next()?.parse().ok()?,
        width: numbers.next()?.parse().ok()?,
        height: numbers.next()?.parse().ok()?,
    };
    numbers.next().is_none().then_some(place)
}

impl Drop for Store {
    fn drop(&mut self) {
        // Closing the channel lets the thread finish what is waiting.
        drop(self.jobs.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Switches to the write-ahead log. SQLite doesn't wait here by itself when
/// another process is creating the same database, so try again.
fn use_wal(db: &Connection) -> rusqlite::Result<()> {
    let give_up = Instant::now() + LONGEST_WAIT;
    loop {
        match db.pragma_update(None, "journal_mode", "WAL") {
            Err(error)
                if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && Instant::now() < give_up =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

fn prepare(db: &mut Connection) -> Result<(), Error> {
    db.busy_timeout(LONGEST_WAIT)?;
    use_wal(db)?;
    // Survive power cuts, not just crashes.
    db.pragma_update(None, "synchronous", "FULL")?;
    db.pragma_update(None, "foreign_keys", true)?;
    // Overwrite what is deleted, because of the cookies.
    db.pragma_update(None, "secure_delete", true)?;

    let change = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = change.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let missing = usize::try_from(version)
        .ok()
        .and_then(|version| MIGRATIONS.get(version..))
        .ok_or(Error::NewerDatabase)?;
    if !missing.is_empty() {
        for migration in missing {
            change.execute_batch(migration)?;
        }
        change.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    change.commit()?;
    Ok(())
}

/// Removes the cookies of a download, also from the write-ahead log.
fn forget_cookies(db: &Connection, id: Id) -> rusqlite::Result<()> {
    let changed = db.execute(
        "UPDATE downloads SET cookies = NULL WHERE id = ?1 AND cookies IS NOT NULL",
        [id],
    )?;
    if changed > 0 {
        // If another process is reading right now, the log is emptied later.
        db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    }
    Ok(())
}

fn write_segments(db: &Connection, id: Id, segments: &[Saved]) -> rusqlite::Result<()> {
    db.execute("DELETE FROM segments WHERE download_id = ?1", [id])?;
    let mut insert = db.prepare_cached(
        "INSERT INTO segments (download_id, start, end, written) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for part in segments {
        insert.execute(params![
            id,
            signed(part.start),
            part.end.map(signed),
            signed(part.written)
        ])?;
    }
    Ok(())
}

fn select(rest: &str) -> String {
    format!(
        "SELECT id, url, page_url, folder, wanted_name, file_name, part_name, size, etag,
         last_modified, resumable, state, problem, message, warning, checksum, speed_limit,
         connections, created_at, finished_at, move_to, category_id, sort, turn IS NOT NULL,
         (SELECT COALESCE(SUM(written), 0) FROM segments WHERE download_id = downloads.id),
         media
         FROM downloads {rest}"
    )
}

fn read(row: &Row) -> rusqlite::Result<Download> {
    let state: String = row.get(11)?;
    let problem: Option<String> = row.get(12)?;
    let checksum: Option<String> = row.get(15)?;
    let media: Option<String> = row.get(25)?;
    Ok(Download {
        id: row.get(0)?,
        url: row.get(1)?,
        page_url: row.get(2)?,
        folder: PathBuf::from(row.get::<_, String>(3)?),
        wanted_name: row.get(4)?,
        file_name: row.get(5)?,
        part_name: row.get(6)?,
        size: row.get::<_, Option<i64>>(7)?.map(unsigned),
        etag: row.get(8)?,
        last_modified: row.get(9)?,
        resumable: row.get(10)?,
        state: State::parse(&state).unwrap_or(State::Failed),
        problem: problem.as_deref().and_then(Problem::parse),
        message: row.get(13)?,
        warning: row.get(14)?,
        checksum: checksum.and_then(|text| text.parse().ok()),
        speed_limit: row.get::<_, Option<i64>>(16)?.map(unsigned),
        connections: row.get(17)?,
        created_at: row.get(18)?,
        finished_at: row.get(19)?,
        move_to: row.get::<_, Option<String>>(20)?.map(PathBuf::from),
        category: row.get(21)?,
        sort: match row.get(22)? {
            1 => Sort::Category,
            2 => Sort::Folder,
            _ => Sort::Off,
        },
        waiting: row.get(23)?,
        written: unsigned(row.get(24)?),
        media: media.and_then(|text| serde_json::from_str(&text).ok()),
    })
}

/// SQLite numbers are signed. No real file comes near the limit.
fn signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| signed(time.as_secs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> Meta {
        Meta {
            size: Some(100),
            etag: Some("\"a\"".into()),
            last_modified: None,
            resumable: true,
        }
    }

    fn piece(start: u64, end: u64, written: u64) -> Saved {
        Saved {
            start,
            end: Some(end),
            written,
        }
    }

    #[tokio::test]
    async fn remembers_downloads_after_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let pieces = vec![piece(0, 50, 20), piece(50, 100, 5)];
        let id = {
            let store = Store::open(&path).unwrap();
            let id = store
                .add(NewDownload::new("http://a.test/b", dir.path()))
                .await
                .unwrap();
            let folder = dir.path().to_path_buf();
            let begun = store
                .begin(id, folder, "b".into(), meta(), pieces.clone())
                .await;
            assert!(begun.unwrap());
            id
        };
        let store = Store::open(&path).unwrap();
        let download = store.get(id).await.unwrap();
        assert_eq!(download.file_name.as_deref(), Some("b"));
        assert_eq!(download.size, Some(100));
        assert_eq!(download.written, 25);
        assert_eq!(store.segments(id).await.unwrap(), pieces);

        store.delete(id).await.unwrap();
        assert!(store.segments(id).await.unwrap().is_empty());
        assert!(matches!(store.get(id).await, Err(Error::NoSuchDownload(_))));
    }

    #[tokio::test]
    async fn remembers_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let chosen = Settings {
            folder: Some(dir.path().join("é, 1")),
            start_without_asking: true,
            appearance: Appearance::Dark,
            language: Some("fr".into()),
            at_once: 5,
            connections: Some(16),
            speed_limit: Some(1 << 20),
            left_types: "pdf txt".into(),
            count_links: true,
            hotkey: true,
            window: Some(Place {
                x: -1200,
                y: 40,
                width: 300,
                height: 136,
            }),
        };
        let store = Store::open(&path).unwrap();
        assert_eq!(store.settings().await.unwrap(), Settings::default());
        store.save_settings(chosen.clone()).await.unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.settings().await.unwrap(), chosen);
        store.save_settings(Settings::default()).await.unwrap();
        assert_eq!(store.settings().await.unwrap(), Settings::default());
    }

    #[tokio::test]
    async fn two_downloads_never_share_a_name() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("test.db")).unwrap();
        let mut results = Vec::new();
        for name in ["File.txt", "file.TXT"] {
            let new = NewDownload::new("http://a.test/b", dir.path());
            let id = store.add(new).await.unwrap();
            let folder = dir.path().to_path_buf();
            let begun = store
                .begin(id, folder, name.into(), meta(), vec![piece(0, 100, 0)])
                .await;
            results.push(begun.unwrap());
        }
        assert_eq!(results, [true, false]);
    }

    /// As when the app and the command line start together for the first time.
    #[test]
    fn several_processes_can_create_the_database() {
        let dir = tempfile::tempdir().unwrap();
        for round in 0..25 {
            let path = dir.path().join(format!("{round}.db"));
            let together = std::sync::Barrier::new(4);
            thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        together.wait();
                        let opened = Store::open(&path);
                        assert!(opened.is_ok(), "round {round}: {opened:?}");
                    });
                }
            });
        }
    }

    #[tokio::test]
    async fn updates_a_database_from_the_first_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(VERSION_1).unwrap();
        db.pragma_update(None, "user_version", 1).unwrap();
        let old =
            "INSERT INTO downloads (url, folder, created_at) VALUES ('http://a.test/b', 'c', 7)";
        db.execute(old, []).unwrap();
        drop(db);
        // The second time, nothing is left to do.
        for _ in 0..2 {
            let store = Store::open(&path).unwrap();
            let download = store.get(1).await.unwrap();
            assert_eq!(
                (download.url.as_str(), download.created_at),
                ("http://a.test/b", 7)
            );
            store.visitor(1).await.unwrap();
            assert!(!download.waiting && download.category.is_none());
            assert_eq!(store.categories().await.unwrap().len(), 6);
        }
    }

    #[tokio::test]
    async fn removed_categories_stay_away() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let store = Store::open(&path).unwrap();
        let first = store.categories().await.unwrap().remove(0);
        let mut new = NewDownload::new("http://a.test/b", dir.path());
        new.category = Some(first.id);
        let id = store.add(new).await.unwrap();
        assert_eq!(store.get(id).await.unwrap().category, Some(first.id));

        store.remove_category(first.id).await.unwrap();
        assert_eq!(store.get(id).await.unwrap().category, None);
        // Someone may still choose one that is gone.
        store.set_category(id, Some(first.id)).await.unwrap();
        assert_eq!(store.get(id).await.unwrap().category, None);
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.categories().await.unwrap().len(), 5);
    }

    #[tokio::test]
    async fn category_names_differ() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("test.db")).unwrap();
        let mut category = Category {
            name: "Éxtra".into(),
            folder: Some(dir.path().join("é")),
            extensions: "x y".into(),
            ..Category::default()
        };
        category.id = store.save_category(category.clone()).await.unwrap();
        assert!(store.categories().await.unwrap().contains(&category));
        category.extensions = "z".into();
        let same = store.save_category(category.clone()).await.unwrap();
        assert_eq!(same, category.id);
        assert_eq!(store.categories().await.unwrap().last(), Some(&category));
        category.id = 0;
        category.name = "éxtra".into();
        let taken = store.save_category(category).await;
        assert!(matches!(taken, Err(Error::NameTaken)));
    }

    #[tokio::test]
    async fn the_queue_keeps_its_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("test.db")).unwrap();
        let mut ids = Vec::new();
        for _ in 0..5 {
            let new = NewDownload::new("http://a.test/b", dir.path());
            ids.push(store.add(new).await.unwrap());
        }
        let [a, b, c, d, done] = ids[..] else {
            panic!();
        };
        store.set_state(done, State::Done, None).await.unwrap();
        store.queue(vec![a, b, done], false).await.unwrap();
        store.queue(vec![c, d], true).await.unwrap();
        let mut order = Vec::new();
        while let Some(id) = store.next_in_queue().await.unwrap() {
            assert!(store.get(id).await.unwrap().waiting);
            order.push(id);
            store.leave_queue(id).await.unwrap();
        }
        assert_eq!(order, [c, d, a, b]);
        store.queue(vec![a], false).await.unwrap();
        store.pause_queue().await.unwrap();
        assert_eq!(store.next_in_queue().await.unwrap(), None);
        assert_eq!(store.get(a).await.unwrap().state, State::Paused);
        assert_eq!(store.get(b).await.unwrap().state, State::Queued);
    }

    #[test]
    fn refuses_a_newer_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        drop(Store::open(&path).unwrap());
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert!(matches!(Store::open(&path), Err(Error::NewerDatabase)));
    }
}
