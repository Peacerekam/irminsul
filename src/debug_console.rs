//! Optional debug console: a separate text window that streams Irminsul's log
//! live, including the packet capture diagnostics.
//!
//! Release builds on Windows have no console (`windows_subsystem = "windows"`),
//! so one is allocated on demand.  It is opened with `--console` on the
//! command line, or from the Bug Report / Power Tools dialogs.
//!
//! Log lines reach the console through [`ConsoleWriter`], which the tracing
//! setup in `main.rs` wraps in a non-blocking writer.  That matters on
//! Windows: selecting text in a console pauses its output, and a blocking
//! writer would freeze every thread that logs, the UI included.

use std::io::{self, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Log filter for the console.  More verbose than the log file's default:
/// it includes the sniffer's handshake and decryption key messages, but not
/// its per-command lines, which would flood the window.
pub const CONSOLE_FILTER: &str = "warn,irminsul=debug,irminsul::wish=info,pktmon=info,\
    auto_artifactarium::connection=info,auto_artifactarium::crypto=info,\
    auto_artifactarium::kcp=info";

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Where console output goes while the console is shown.
static OUTPUT: Mutex<Option<Box<dyn Write + Send>>> = Mutex::new(None);

/// Whether the console is shown.  Checked by the console's log filter so no
/// log line is formatted for it while it is hidden.
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Show the console window.  Showing it again while it is shown does nothing.
pub fn show() -> anyhow::Result<()> {
    if is_enabled() {
        return Ok(());
    }

    let output = platform::open()?;
    *OUTPUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(output);
    ENABLED.store(true, Ordering::Relaxed);

    write_raw(&format!(
        "=== Irminsul {} debug console ===\n\
         Closing this window also closes Irminsul.  Turn the console off from\n\
         the Bug Report dialog (bug icon, bottom right) instead.\n\
         Selecting text here pauses the log until you press Enter or Esc.\n\n",
        env!("CARGO_PKG_VERSION")
    ));
    Ok(())
}

/// Hide the console window.
pub fn hide() {
    if !ENABLED.swap(false, Ordering::Relaxed) {
        return;
    }
    // Drop our handle on the console before releasing it.
    *OUTPUT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    platform::close();
}

fn write_raw(text: &str) {
    let mut output = OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(output) = output.as_mut() {
        let _ = output.write_all(text.as_bytes());
        let _ = output.flush();
    }
}

/// [`Write`] sink for the console's tracing layer.  Output is dropped while
/// the console is hidden.
pub struct ConsoleWriter;

impl Write for ConsoleWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut output = OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(output) = output.as_mut() {
            // A console that went away must not break logging.
            let _ = output.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut output = OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(output) = output.as_mut() {
            let _ = output.flush();
        }
        Ok(())
    }
}

#[cfg(windows)]
mod platform {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    use anyhow::Context;
    use windows::Win32::Foundation::{FALSE, TRUE};
    use windows::Win32::System::Console::{
        AllocConsole, CTRL_BREAK_EVENT, CTRL_C_EVENT, FreeConsole, GetConsoleWindow,
        SetConsoleCtrlHandler, SetConsoleOutputCP, SetConsoleTitleW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DeleteMenu, GetSystemMenu, MF_BYCOMMAND, SC_CLOSE,
    };
    use windows::core::{BOOL, w};

    /// Set when we allocated the console, and so may free it.  Debug builds
    /// already have one (the terminal they were started from), which must
    /// not be freed.
    static ALLOCATED: AtomicBool = AtomicBool::new(false);

    const CP_UTF8: u32 = 65001;

    pub fn open() -> anyhow::Result<Box<dyn Write + Send>> {
        unsafe {
            if GetConsoleWindow().is_invalid() {
                AllocConsole().context("Unable to open a console window")?;
                ALLOCATED.store(true, Ordering::Relaxed);

                let _ = SetConsoleTitleW(w!("Irminsul debug console"));

                // Closing a console window kills the process it belongs to,
                // so remove the close button.  Not every console host
                // honours this (Windows Terminal tabs ignore it), hence the
                // warning in the banner as well.
                let window = GetConsoleWindow();
                let menu = GetSystemMenu(window, false);
                if !menu.is_invalid() {
                    let _ = DeleteMenu(menu, SC_CLOSE, MF_BYCOMMAND);
                }
            }

            // Ctrl+C in the console would otherwise kill Irminsul.
            let _ = SetConsoleCtrlHandler(Some(ignore_ctrl_c), true);
            let _ = SetConsoleOutputCP(CP_UTF8);
        }

        // Write to the console itself rather than stdout: stdout may have
        // been redirected by whatever started Irminsul.
        let console = std::fs::OpenOptions::new()
            .write(true)
            .open("CONOUT$")
            .context("Unable to write to the console window")?;
        Ok(Box::new(console))
    }

    pub fn close() {
        if ALLOCATED.swap(false, Ordering::Relaxed) {
            unsafe {
                let _ = FreeConsole();
            }
        }
    }

    unsafe extern "system" fn ignore_ctrl_c(ctrl_type: u32) -> BOOL {
        if ctrl_type == CTRL_C_EVENT || ctrl_type == CTRL_BREAK_EVENT {
            TRUE
        } else {
            FALSE
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::io::Write;

    /// Outside Windows the "console" is the terminal Irminsul was started
    /// from, if any.
    pub fn open() -> anyhow::Result<Box<dyn Write + Send>> {
        Ok(Box::new(std::io::stdout()))
    }

    pub fn close() {}
}
