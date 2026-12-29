//! The desktop app: tray icon and windows.
//!
//! Slint runs on the main thread and the download engine on tokio's threads.
//! They only send each other messages, so nothing the window does can hold up a
//! download.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod backend;
mod browser;
mod instance;
mod ui;
mod view;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use oxihaul_engine::{Config, Engine};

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
                let _ = oxihaul_platform::notify("Oxihaul can't start", &error.to_string());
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
        return instance::quit(&data_dir);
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
    if usual && let Err(error) = browser::register(&data_dir) {
        tracing::warn!("Firefox can't reach Oxihaul: {error}");
    }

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
    ui::start(commands.clone(), settings)?;
    runtime.spawn(backend::run(engine, receiver, !options.no_notifications));
    let _lock = instance.serve(commands);
    if !options.tray {
        ui::open()?;
    }
    // Neither the windows nor the tray icon keep the app alive: only Quit ends it.
    slint::run_event_loop_until_quit()?;
    ui::stop();
    runtime.shutdown_timeout(Duration::from_secs(2));
    Ok(())
}

fn set_up_notifications(data_dir: &Path) -> Result<()> {
    let icon = data_dir.join("icon.png");
    if !icon.exists() {
        fs::write(&icon, include_bytes!("../assets/icon.png"))?;
    }
    Ok(oxihaul_platform::set_up_notifications(
        &std::path::absolute(icon)?,
    )?)
}
