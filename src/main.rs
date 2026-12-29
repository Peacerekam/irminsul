#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // hide console window on Windows in release

use std::fmt::Display;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result};
use clap::Parser;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tracing_appender::rolling::Rotation;
use tracing_subscriber::filter::{FilterExt, filter_fn};
use tracing_subscriber::prelude::*;
use tracing_subscriber::{EnvFilter, reload};

use crate::player_data::ExportSettings;

mod admin;
mod app;
mod capture;
mod debug_console;
mod good;
mod monitor;
mod network;
mod player_data;
mod redact;
mod rsc;
mod signing;
mod stygian;
mod update;
mod wish;

const APP_ID: &str = "Irminsul";

#[derive(Clone, Copy, Debug)]
pub enum ConfirmationType {
    Initial,
    Update,
}

#[derive(Clone, Debug)]
pub enum State {
    Starting,
    CheckingForUpdate,
    WaitingForUpdateConfirmation(String),
    Updating,
    /// `needs_caps` is set when the update dropped the packet capture
    /// permissions the user had granted, and they need to be re-granted.
    Updated {
        needs_caps: bool,
    },
    CheckingForData,
    WaitingForDownloadConfirmation(ConfirmationType),
    Downloading,
    Main,
}

#[derive(Debug)]
pub enum Message {
    UpdateAcknowledged,
    UpdateCanceled,
    DownloadAcknowledged,
    StartCapture,
    StopCapture,
    ExportGenshinOptimizer(ExportSettings, oneshot::Sender<Result<String>>),
    ExportStygian(oneshot::Sender<Result<String>>),
    GetWishUrl(oneshot::Sender<Result<String>>),
    DisableRsc,
}

#[derive(Clone, Debug)]
pub struct DataUpdated {
    achievements_updated: Option<Instant>,
    characters_updated: Option<Instant>,
    items_updated: Option<Instant>,
    stygian_updated: Option<Instant>,
}

impl DataUpdated {
    pub fn new() -> Self {
        Self {
            achievements_updated: None,
            characters_updated: None,
            items_updated: None,
            stygian_updated: None,
        }
    }
}

impl Default for DataUpdated {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug)]
pub struct AppState {
    state: State,
    capturing: bool,
    /// Why the last capture stopped on its own, shown under Packet Capture.
    capture_error: Option<String>,
    /// Why capture looks stuck, shown under Packet Capture.
    capture_hint: Option<monitor::CaptureHint>,
    updated: DataUpdated,
    rsc: RscNotice,
}

/// What Packet Capture shows about packets lost to Receive Segment
/// Coalescing.  See [`rsc`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RscNotice {
    /// No packets lost so far.
    None,
    /// Packets are lost: offer to turn RSC off on these adapters.
    Offer(Vec<String>),
    Disabling,
    /// RSC was turned off on these adapters.
    Disabled(Vec<String>),
    Failed(String),
    /// Packets are lost but no adapter has RSC on.
    NotFound,
    /// Packets are still lost after Irminsul turned RSC off.
    StillLost,
}

impl AppState {
    fn new() -> Self {
        AppState {
            state: State::Starting,
            capturing: false,
            capture_error: None,
            capture_hint: None,
            updated: DataUpdated::new(),
            rsc: RscNotice::None,
        }
    }
}

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    #[arg(long, default_value_t = false)]
    no_admin: bool,

    #[arg(
        long = "capture-backend",
        value_enum,
        default_value_t = capture::DEFAULT_CAPTURE_BACKEND_TYPE
    )]
    capture_backend: capture::BackendType,

    /// Open a debug console window showing the live log.
    #[arg(long, default_value_t = false)]
    console: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, Default)]
pub enum TracingLevel {
    #[default]
    Default,
    VerboseInfo,
    VerboseDebug,
    VerboseTrace,
}

impl Display for TracingLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TracingLevel::Default => write!(f, "Default"),
            TracingLevel::VerboseInfo => write!(f, "Verbose Info"),
            TracingLevel::VerboseDebug => write!(f, "Verbose Debug"),
            TracingLevel::VerboseTrace => write!(f, "Verbose Trace"),
        }
    }
}

impl TracingLevel {
    fn get_filter(&self) -> &'static str {
        match self {
            TracingLevel::Default => {
                if cfg!(debug_assertions) {
                    "info"
                } else {
                    "warn,irminsul=info"
                }
            }
            TracingLevel::VerboseInfo => "info",
            TracingLevel::VerboseDebug => "debug",
            TracingLevel::VerboseTrace => "trace",
        }
    }
}

struct ReloadHandle(reload::Handle<EnvFilter, tracing_subscriber::Registry>);

impl ReloadHandle {
    pub fn set_filter(&mut self, filter: &str) {
        if let Err(e) = self.0.reload(filter) {
            tracing::warn!("Failed to set tracing filter to \"{filter}\": {e}");
        }
        tracing::info!("Set tracing filter to \"{filter}\"");
    }
}

fn main() -> eframe::Result {
    let (_guards, reload_handle) = tracing_init().unwrap();
    install_panic_hook();

    let args = Args::parse();

    if !args.no_admin {
        #[cfg(any(windows, unix))]
        admin::ensure_admin();
    }

    // After the admin check: elevating relaunches Irminsul with the same
    // arguments, and the elevated instance is the one that should show it.
    if args.console {
        if let Err(e) = debug_console::show() {
            tracing::error!("{e:#}");
        }
    }

    let capture_backend = args.capture_backend;
    log_environment(capture_backend);

    // In case the last run turned Receive Segment Coalescing off and didn't
    // exit cleanly.
    rsc::restore_if_needed();

    let background_image_size = [1600., 1000.];

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(background_image_size.map(|v| v * 0.5))
            .with_resizable(false)
            .with_decorations(false)
            .with_icon(
                // NOTE: Adding an icon is optional
                eframe::icon_data::from_png_bytes(&include_bytes!("../assets/icon-256.png")[..])
                    .expect("Failed to load icon"),
            ),
        persist_window: false,
        ..Default::default()
    };
    let result = eframe::run_native(
        "Irminsul",
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(app::IrminsulApp::new(
                cc,
                reload_handle,
                capture_backend,
            )))
        }),
    );

    rsc::restore_if_needed();
    result
}

fn log_dir() -> Result<PathBuf> {
    let mut dir = eframe::storage_dir(APP_ID).context("Storage dir not found")?;
    dir.push("log");
    println!("Log folder: {}", dir.display());
    Ok(dir)
}

fn open_log_dir() -> Result<()> {
    let dir = log_dir()?;
    open::that(dir)?;
    Ok(())
}

/// Log what is needed to tell why capture might not work on someone else's
/// machine.  Logged at startup, and again when the debug console is opened so
/// it shows up there too.
pub fn log_environment(capture_backend: capture::BackendType) {
    tracing::info!("Irminsul {}", env!("CARGO_PKG_VERSION"));
    tracing::info!("Executable: {}", admin::current_exe_path());
    tracing::info!(
        "Arguments: {:?}",
        std::env::args().skip(1).collect::<Vec<_>>()
    );
    tracing::info!("Capture backend: {capture_backend:?}");

    #[cfg(windows)]
    {
        let is_admin: bool = unsafe { windows::Win32::UI::Shell::IsUserAnAdmin().into() };
        tracing::info!("Running as administrator: {is_admin}");
        tracing::info!("Windows: {}", windows_version());
    }
    #[cfg(unix)]
    tracing::info!(
        "Running as root: {}, CAP_NET_RAW: {}",
        admin::is_root(),
        admin::has_cap_net_raw()
    );

    match log_dir() {
        Ok(dir) => tracing::info!("Log folder: {}", dir.display()),
        Err(e) => tracing::warn!("Log folder unknown: {e}"),
    }
}

/// Windows version and build, from the registry.
#[cfg(windows)]
fn windows_version() -> String {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{HSTRING, w};

    let read = |name: &str| -> Option<String> {
        let mut buf = [0u16; 128];
        let mut size = std::mem::size_of_val(&buf) as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
                &HSTRING::from(name),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if status.is_err() {
            return None;
        }
        let len = (size as usize / 2).saturating_sub(1).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    };

    let build = read("CurrentBuild").unwrap_or("unknown".into());
    let mut product = read("ProductName").unwrap_or("unknown".into());
    // Windows 11 still calls itself Windows 10 here; the build tells them apart.
    if build.parse::<u32>().is_ok_and(|build| build >= 22000) {
        product = product.replace("Windows 10", "Windows 11");
    }
    format!(
        "{product} {} (build {build})",
        read("DisplayVersion").unwrap_or_default(),
    )
}

/// Send panics to the log.  Release builds on Windows have no console, so a
/// panic in a background task would otherwise vanish without a trace.
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("panic: {info}");
        default_hook(info);
    }));
}

fn tracing_init() -> Result<(
    [tracing_appender::non_blocking::WorkerGuard; 2],
    ReloadHandle,
)> {
    let appender = tracing_appender::rolling::Builder::new()
        .filename_prefix("log")
        .rotation(Rotation::DAILY)
        .max_log_files(7)
        .build(log_dir()?)?;
    let (non_blocking_appender, file_guard) =
        tracing_appender::non_blocking(redact::RedactKeys(appender));

    // Each output has its own filter: the log file's level is set from Power
    // Tools, while the console always shows the capture diagnostics.
    let file_filter = EnvFilter::new(TracingLevel::default().get_filter());
    let (file_filter, reload_handle) = reload::Layer::new(file_filter);
    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(non_blocking_appender)
        .with_ansi(false)
        .with_filter(file_filter);

    let (console_writer, console_guard) =
        tracing_appender::non_blocking(redact::RedactKeys(debug_console::ConsoleWriter));
    let console_filter = EnvFilter::new(debug_console::CONSOLE_FILTER)
        .and(filter_fn(|_| debug_console::is_enabled()));
    let console_layer = tracing_subscriber::fmt::layer()
        .with_writer(console_writer)
        .with_ansi(false)
        .with_filter(console_filter);

    let drop_detector =
        rsc::DropDetector.with_filter(tracing_subscriber::filter::LevelFilter::WARN);

    tracing_subscriber::registry()
        .with(file_layer)
        .with(console_layer)
        .with(drop_detector)
        .init();
    tracing::info!("Tracing initialized and logging to file.");

    Ok(([file_guard, console_guard], ReloadHandle(reload_handle)))
}
