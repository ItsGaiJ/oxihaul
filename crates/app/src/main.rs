//! The desktop app: tray icon and windows.
//!
//! Slint runs on the main thread and the download engine on tokio's threads.
//! They only send each other messages, so nothing the window does can hold up a
//! download.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod backend;
mod browser;
mod copied;
mod grab;
mod instance;
mod menu;
mod results;
mod ui;
mod update;
mod view;
mod words;

use std::error::Error;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use oxihaul_engine::{Config, Engine};
use oxihaul_protocol::Request;

/// The picture in notifications, in the data folder.
const ICON: &str = "icon.png";

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Download manager. Starting it again shows the window of the running one.
#[derive(Parser)]
#[command(name = "oxihaul", version)]
struct Options {
    /// Start with only the tray icon
    #[arg(long)]
    tray: bool,
    /// Pause all downloads and end the running app
    #[arg(long, conflicts_with = "tray")]
    quit: bool,
    /// End the running app, and go on with its downloads at the next start
    #[arg(long, conflicts_with_all = ["tray", "quit"])]
    suspend: bool,
    /// Tell Firefox where the bridge is, without starting
    #[arg(long, conflicts_with_all = ["tray", "quit", "suspend", "unregister"])]
    register: bool,
    /// Take back what Oxihaul set outside its own folders: starting at login,
    /// its name for notifications and its place in Firefox
    #[arg(long, conflicts_with_all = ["tray", "quit", "suspend"])]
    unregister: bool,
    /// Folder for the database, instead of the usual one. Firefox keeps using
    /// the app with the usual one
    #[arg(long, env = "OXIHAUL_DATA_DIR", value_name = "FOLDER")]
    data_dir: Option<PathBuf>,
    /// Never show notifications
    #[arg(long, env = "OXIHAUL_NO_NOTIFICATIONS")]
    no_notifications: bool,
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_env("OXIHAUL_LOG"))
        .with_writer(std::io::stderr)
        .init();
    let options = Options::parse();
    let quiet = options.no_notifications;
    match run(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            if !quiet {
                // There's no console to read the error from.
                let title = words::tr("Oxihaul can't start");
                let _ = oxihaul_platform::notify(&title, &error.to_string());
            }
            ExitCode::FAILURE
        }
    }
}

fn run(options: Options) -> Result<()> {
    let (data_dir, usual) = match options.data_dir {
        Some(folder) => (folder, false),
        None => (oxihaul_platform::data_dir()?, true),
    };
    fs::create_dir_all(&data_dir)?;
    if options.quit {
        return instance::end(&data_dir, &Request::Quit);
    }
    if options.suspend {
        return instance::end(&data_dir, &Request::Suspend);
    }
    if options.register {
        return browser::register(&data_dir);
    }
    if options.unregister {
        return unregister(&data_dir);
    }
    let Some(instance) = instance::claim(&data_dir, !options.tray)? else {
        return Ok(());
    };
    if !options.no_notifications
        && let Err(error) = set_up_notifications(&data_dir)
    {
        tracing::info!("no notifications: {error}");
    }
    // At every start, in case the app has moved.
    if usual {
        if let Err(error) = browser::register(&data_dir) {
            tracing::warn!("Firefox can't reach Oxihaul: {error}");
        }
        if let Err(error) = oxihaul_platform::repair_autostart() {
            tracing::debug!("starting at login wasn't checked: {error}");
        }
    }
    update::clean_up(&data_dir);

    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let engine = {
        let _inside = runtime.enter();
        Engine::open(Config::new(&data_dir))?
    };
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let settings = runtime.block_on(engine.settings())?;
    let lists = runtime.block_on(backend::lists(&engine))?;
    words::choose(settings.language.as_deref());
    ui::start(commands.clone(), settings.clone(), lists)?;
    runtime.spawn(backend::run(
        engine,
        receiver,
        settings,
        data_dir,
        !options.no_notifications,
    ));
    let lock = instance.serve(commands);
    if !options.tray {
        ui::open()?;
    }
    // Neither the windows nor the tray icon keep the app alive: only Quit ends it.
    slint::run_event_loop_until_quit()?;
    ui::stop();
    runtime.shutdown_timeout(Duration::from_secs(2));
    drop(lock);
    Ok(())
}

/// The opposite of what a start does. Leaves the settings and the list alone.
fn unregister(data_dir: &Path) -> Result<()> {
    let results = [
        oxihaul_platform::set_autostart(false),
        oxihaul_platform::remove_notifications(),
        oxihaul_platform::unregister_bridge(oxihaul_protocol::BRIDGE),
    ];
    for result in results {
        match result {
            // Then there's nothing to take back either.
            Ok(()) | Err(oxihaul_platform::Error::Unsupported(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    // Only Firefox and the notifications read these.
    for name in ["firefox.json", ICON] {
        match fs::remove_file(data_dir.join(name)) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    Ok(())
}

fn set_up_notifications(data_dir: &Path) -> Result<()> {
    let icon = data_dir.join(ICON);
    let drawn = include_bytes!("../assets/icon.png");
    // An older Oxihaul may have left its own.
    if fs::read(&icon).ok().as_deref() != Some(drawn.as_slice()) {
        fs::write(&icon, drawn)?;
    }
    Ok(oxihaul_platform::set_up_notifications(
        &std::path::absolute(icon)?,
    )?)
}
