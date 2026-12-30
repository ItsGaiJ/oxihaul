//! Command line for trying and testing the engine.

mod units;

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use oxihaul_engine::{
    Checksum, Config, Download, Engine, Id, MAX_CONNECTIONS, NewDownload, Problem, Progress,
    Running, Sort, State,
};
use tokio::time::{Instant, sleep};
use units::{bytes, parse_speed};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Download files with Oxihaul.
#[derive(Parser)]
#[command(name = "oxihaul-cli", version)]
struct Cli {
    /// Folder for the database, instead of the usual one
    #[arg(long, global = true, env = "OXIHAUL_DATA_DIR", value_name = "FOLDER")]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Add links and download them
    Add(Add),
    /// Show all downloads
    List,
    /// Pause downloads, even if another window runs them
    Pause(Selection),
    /// Continue downloads
    Resume(Resume),
    /// Remove downloads from the list, and their unfinished files
    Remove {
        #[arg(required = true)]
        ids: Vec<Id>,
        /// Delete finished files too
        #[arg(long)]
        delete_file: bool,
    },
}

#[derive(Args)]
struct Add {
    #[arg(required = true, value_name = "LINK")]
    links: Vec<String>,
    /// Folder for the files, instead of the one in the settings
    #[arg(short, long, value_name = "FOLDER")]
    dir: Option<PathBuf>,
    /// File name, for a single link
    #[arg(short, long)]
    name: Option<String>,
    /// Page where the link was found
    #[arg(long, value_name = "LINK")]
    page: Option<String>,
    /// Expected SHA-256 or SHA-512, for a single link
    #[arg(long)]
    checksum: Option<Checksum>,
    /// Most connections for each file
    #[arg(short, long, value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_CONNECTIONS)))]
    connections: Option<u32>,
    /// Add to the list without downloading
    #[arg(long)]
    queue: bool,
    #[command(flatten)]
    limits: Limits,
}

#[derive(Args)]
struct Selection {
    #[arg(required_unless_present = "all")]
    ids: Vec<Id>,
    /// Every unfinished download
    #[arg(long, conflicts_with = "ids")]
    all: bool,
}

#[derive(Args)]
struct Resume {
    #[command(flatten)]
    selection: Selection,
    /// Replace an expired link and keep the progress
    #[arg(long, value_name = "LINK", conflicts_with = "all")]
    link: Option<String>,
    /// Throw away the progress and start over
    #[arg(long)]
    restart: bool,
    #[command(flatten)]
    limits: Limits,
}

#[derive(Args)]
struct Limits {
    /// Speed limit for each download, such as 500K or 2M (0 for none)
    #[arg(long, value_name = "SPEED", value_parser = parse_speed)]
    limit: Option<u64>,
    /// Speed limit for all of them together
    #[arg(long, value_name = "SPEED", value_parser = parse_speed)]
    total_limit: Option<u64>,
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_env("OXIHAUL_LOG"))
        .with_writer(std::io::stderr)
        .init();
    match run(Cli::parse()).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("Error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Returns whether everything worked.
async fn run(cli: Cli) -> Result<bool> {
    let data_dir = match cli.data_dir {
        Some(folder) => folder,
        None => oxihaul_platform::data_dir()?,
    };
    let engine = Engine::open(Config::new(data_dir))?;
    match cli.command {
        Command::Add(options) => add(&engine, options).await,
        Command::List => {
            list(&engine.list().await?);
            Ok(true)
        }
        Command::Pause(selection) => {
            let ids = if selection.all {
                let downloads = engine.list().await?;
                let running = |d: &&Download| d.state == State::Queued || d.state.is_active();
                downloads.iter().filter(running).map(|d| d.id).collect()
            } else {
                selection.ids
            };
            for id in ids {
                engine.pause(id).await?;
                println!("{id}: paused");
            }
            Ok(true)
        }
        Command::Resume(options) => resume(&engine, options).await,
        Command::Remove { ids, delete_file } => {
            for id in ids {
                engine.remove(id, delete_file).await?;
                println!("{id}: removed");
            }
            Ok(true)
        }
    }
}

async fn add(engine: &Engine, options: Add) -> Result<bool> {
    if options.links.len() > 1 && (options.name.is_some() || options.checksum.is_some()) {
        return Err("--name and --checksum work with a single link".into());
    }
    // A chosen folder counts more than that of a category.
    let sort = match options.dir {
        Some(_) => Sort::Category,
        None => Sort::Folder,
    };
    let folder = match options.dir {
        Some(folder) => folder,
        None => match engine.settings().await?.folder {
            Some(folder) => folder,
            None => oxihaul_platform::downloads_dir()?,
        },
    };
    let mut ids = Vec::new();
    for link in options.links {
        let new = NewDownload {
            page_url: options.page.clone(),
            file_name: options.name.clone(),
            checksum: options.checksum.clone(),
            speed_limit: options.limits.limit.filter(|&limit| limit > 0),
            connections: options.connections,
            sort,
            ..NewDownload::new(link, &folder)
        };
        let id = engine.add(new).await?;
        println!("{id}: added");
        ids.push(id);
    }
    if options.queue {
        return Ok(true);
    }
    engine.set_speed_limit(options.limits.total_limit);
    follow(engine, ids).await
}

async fn resume(engine: &Engine, options: Resume) -> Result<bool> {
    let ids = choose(engine, options.selection).await?;
    if options.link.is_some() && ids.len() > 1 {
        return Err("--link works with a single download".into());
    }
    for &id in &ids {
        if let Some(link) = &options.link {
            engine.replace_link(id, link).await?;
        }
        if options.restart {
            engine.restart(id).await?;
        }
        if let Some(limit) = options.limits.limit {
            let limit = Some(limit).filter(|&limit| limit > 0);
            engine.set_download_speed_limit(id, limit).await?;
        }
    }
    engine.set_speed_limit(options.limits.total_limit);
    follow(engine, ids).await
}

async fn choose(engine: &Engine, selection: Selection) -> Result<Vec<Id>> {
    if !selection.all {
        return Ok(selection.ids);
    }
    let downloads = engine.list().await?;
    Ok(downloads
        .iter()
        .filter(|download| download.state != State::Done)
        .map(|download| download.id)
        .collect())
}

/// Runs downloads until all have ended. Ctrl+C pauses them.
async fn follow(engine: &Engine, ids: Vec<Id>) -> Result<bool> {
    let mut running = Vec::new();
    let mut all_done = true;
    for id in ids {
        match engine.start(id).await {
            Ok(download) => running.push(download),
            Err(error) => {
                eprintln!("{id}: {error}");
                all_done = false;
            }
        }
    }
    let mut screen = Screen::new(&running);
    let mut stopping = false;
    // Kept outside the loop, so no key press is missed in between.
    let mut interrupted = std::pin::pin!(tokio::signal::ctrl_c());
    while !running.is_empty() {
        tokio::select! {
            () = sleep(Duration::from_millis(250)) => {}
            _ = &mut interrupted, if !stopping => {
                stopping = true;
                engine.pause_all().await?;
            }
        }
        let mut left = Vec::new();
        for download in running {
            let progress = download.progress().borrow().clone();
            if progress.ended {
                screen.clear();
                report(download.id, &progress);
                all_done &= progress.state == State::Done;
            } else {
                left.push(download);
            }
        }
        running = left;
        screen.draw(&running);
    }
    Ok(all_done)
}

fn report(id: Id, progress: &Progress) {
    let name = progress.file_name.as_deref().unwrap_or("download");
    if let Some(warning) = &progress.warning {
        println!("{id}: Warning: {warning}");
    }
    match progress.state {
        State::Done => println!("{id}: done, {name}"),
        State::Paused if progress.problem.is_none() => {
            println!("{id}: paused. Continue with: oxihaul-cli resume {id}");
        }
        _ => {
            let message = progress
                .message
                .as_deref()
                .unwrap_or("Something went wrong.");
            println!("{id}: {message}");
            if let Some(hint) = hint(id, progress.state, progress.problem) {
                println!("   {hint}");
            }
        }
    }
}

fn hint(id: Id, state: State, problem: Option<Problem>) -> Option<String> {
    Some(match (state, problem) {
        (State::LinkExpired, _) => {
            format!("With a new link: oxihaul-cli resume {id} --link <LINK>")
        }
        (_, Some(Problem::Changed | Problem::Damaged | Problem::Checksum)) => {
            format!("To start over: oxihaul-cli resume {id} --restart")
        }
        (_, Some(Problem::Server) | None) => return None,
        _ => format!("To try again: oxihaul-cli resume {id}"),
    })
}

/// One line that keeps changing, shown only in a real terminal.
struct Screen {
    visible: bool,
    drawn: bool,
    received: u64,
    since: Instant,
    speed: f64,
}

impl Screen {
    fn new(running: &[Running]) -> Self {
        Self {
            visible: std::io::stderr().is_terminal(),
            drawn: false,
            received: total(running),
            since: Instant::now(),
            speed: 0.0,
        }
    }

    fn clear(&mut self) {
        if self.drawn {
            eprint!("\r\x1b[K");
            self.drawn = false;
        }
    }

    fn draw(&mut self, running: &[Running]) {
        if !self.visible || running.is_empty() {
            return;
        }
        let received = total(running);
        let seconds = self.since.elapsed().as_secs_f64();
        if seconds > 0.0 {
            // A finished download leaves the total, so never go below zero.
            let now = received.saturating_sub(self.received) as f64 / seconds;
            self.speed = self.speed * 0.7 + now * 0.3;
        }
        (self.received, self.since) = (received, Instant::now());
        let size: Option<u64> = running
            .iter()
            .map(|download| download.progress().borrow().size)
            .sum();
        let done = match size {
            Some(size) if size > 0 => format!(
                "{} of {} ({}%)",
                bytes(received),
                bytes(size),
                received * 100 / size
            ),
            _ => bytes(received),
        };
        let state = running[0].progress().borrow().state;
        let what = match running.len() {
            1 => label(state).to_owned(),
            count => format!("{count} downloads"),
        };
        let speed = bytes(self.speed as u64);
        eprint!("\r\x1b[K{what}: {done}, {speed}/s");
        let _ = std::io::stderr().flush();
        self.drawn = true;
    }
}

fn total(running: &[Running]) -> u64 {
    running
        .iter()
        .map(|download| download.progress().borrow().received)
        .sum()
}

fn label(state: State) -> &'static str {
    match state {
        State::Queued => "Queued",
        State::Connecting => "Connecting",
        State::Downloading => "Downloading",
        State::Finishing => "Finishing",
        State::Done => "Done",
        State::Paused => "Paused",
        State::WaitingToRetry => "Waiting to retry",
        State::LinkExpired => "Link expired",
        State::Failed => "Failed",
    }
}

fn list(downloads: &[Download]) {
    if downloads.is_empty() {
        println!("No downloads.");
        return;
    }
    println!("{:>4}  {:<16}  {:>22}  NAME", "ID", "STATE", "PROGRESS");
    for download in downloads {
        let done = match download.size {
            Some(size) => format!("{} of {}", bytes(download.written), bytes(size)),
            None => bytes(download.written),
        };
        let name = download
            .file_name
            .as_deref()
            .or(download.wanted_name.as_deref())
            .unwrap_or("(not known yet)");
        let state = label(download.state);
        println!("{:>4}  {state:<16}  {done:>22}  {name}", download.id);
        if let Some(message) = &download.message {
            println!("      {message}");
        }
    }
}
