//! Works around network adapters merging game packets with Receive Segment
//! Coalescing (RSC).
//!
//! With RSC on, some adapters (Realtek 2.5GbE, for one) merge several
//! incoming datagrams of one flow into a single large packet before pktmon
//! sees it.  pktmon's real-time stream can't take packets over 9 000 bytes,
//! so it drops them, reporting warning reason 122 (`ERROR_INSUFFICIENT_BUFFER`)
//! for a 9 064 byte packet.  Since game 7.1 that loses login data as well as
//! large replies such as the Stygian Onslaught history.  See
//! <https://github.com/konkers/irminsul/issues/163>.
//!
//! Irminsul notices these drops by watching for that warning in the log (see
//! [`DropDetector`]), and offers to turn RSC off on the physical adapters
//! that have it on.  Before doing so it writes a marker file listing what to
//! turn back on, which happens when Irminsul closes, or on its next start if
//! it didn't close cleanly.

use std::fmt::Debug;
use std::sync::atomic::{AtomicU64, Ordering};

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

/// Start of the warning the pktmon crate logs when the stream drops a packet
/// too large for its buffer.
const DROP_WARNING: &str = "Packet monitor stream warning reason: 122,";

static OVERSIZED_DROPS: AtomicU64 = AtomicU64::new(0);

/// How many packets pktmon has dropped for being too large since Irminsul
/// started.
pub fn oversized_drops() -> u64 {
    OVERSIZED_DROPS.load(Ordering::Relaxed)
}

/// Tracing layer counting pktmon's oversized packet drops.  pktmon reports
/// them only through its log, so this is the one place they can be seen.
/// Give it a WARN level filter so it doesn't enable more verbose events.
pub struct DropDetector;

impl<S: Subscriber> Layer<S> for DropDetector {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        if *event.metadata().level() != Level::WARN {
            return;
        }
        let mut visitor = DropVisitor(false);
        event.record(&mut visitor);
        if visitor.0 {
            OVERSIZED_DROPS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct DropVisitor(bool);

impl Visit for DropVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.0 = value.starts_with(DROP_WARNING);
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}").starts_with(DROP_WARNING);
        }
    }
}

/// A network adapter with RSC on, and which IP versions it is on for.  Field
/// names match `Get-NetAdapterRsc`'s output.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Adapter {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "IPv4Enabled")]
    pub ipv4: bool,
    #[serde(rename = "IPv6Enabled")]
    pub ipv6: bool,
}

#[cfg(windows)]
pub use platform::{active_adapters, disable, restore_if_needed};

#[cfg(windows)]
mod platform {
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;

    use anyhow::{Context, Result, bail};

    use super::Adapter;
    use crate::APP_ID;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// Environment variable passing adapters to the PowerShell scripts as
    /// JSON, so their names need no quoting.
    const ADAPTERS_ENV: &str = "IRMINSUL_RSC_ADAPTERS";

    /// Physical adapters whose RSC is working.  Virtual adapters (Hyper-V,
    /// VPNs) are left alone: turning RSC off there could disturb them, and
    /// the problem reported so far is with physical ones.
    pub fn active_adapters() -> Result<Vec<Adapter>> {
        let output = powershell(
            "$names = @(Get-NetAdapter -Physical | ForEach-Object Name)
             $active = @()
             if ($names) {
                 $active = @(Get-NetAdapterRsc -Name $names -ErrorAction SilentlyContinue |
                     Where-Object { $_.IPv4OperationalState -or $_.IPv6OperationalState } |
                     Select-Object Name, IPv4Enabled, IPv6Enabled)
             }
             ConvertTo-Json -InputObject $active -Compress",
            None,
        )?;
        serde_json::from_str(&output)
            .with_context(|| format!("Unexpected adapter list from PowerShell: {output}"))
    }

    /// Turn RSC off on [`active_adapters`], leaving a marker so it is turned
    /// back on later.  Returns the adapters changed.
    pub fn disable() -> Result<Vec<Adapter>> {
        let adapters = active_adapters()?;
        if adapters.is_empty() {
            bail!("no network adapter has Receive Segment Coalescing on");
        }

        // Keep adapters from an earlier marker: they are off now, so this
        // query no longer lists them.
        let marker = marker_path()?;
        let mut restore = read_marker(&marker);
        for adapter in &adapters {
            if !restore.iter().any(|a| a.name == adapter.name) {
                restore.push(adapter.clone());
            }
        }
        fs::write(&marker, serde_json::to_string(&restore)?)
            .with_context(|| format!("Unable to write {}", marker.display()))?;

        let result = powershell(
            "$ErrorActionPreference = 'Stop'
             foreach ($a in ($env:IRMINSUL_RSC_ADAPTERS | ConvertFrom-Json)) {
                 Disable-NetAdapterRsc -Name $a.Name -Confirm:$false
             }",
            Some(&adapters),
        );
        if let Err(e) = result {
            // Some may have been turned off before the failure.
            restore_if_needed();
            return Err(e);
        }

        let names = adapters.iter().map(|a| a.name.as_str()).collect::<Vec<_>>();
        match active_adapters() {
            Ok(still_on) if still_on.iter().any(|a| names.contains(&a.name.as_str())) => {
                bail!("Receive Segment Coalescing is still on after turning it off")
            }
            Ok(_) => tracing::info!("Turned off Receive Segment Coalescing on {names:?}"),
            Err(e) => tracing::warn!(
                "Turned off Receive Segment Coalescing on {names:?}, but can't confirm: {e:#}"
            ),
        }
        Ok(adapters)
    }

    /// Turn RSC back on wherever Irminsul turned it off.  Called on exit,
    /// and on start in case the last run didn't exit cleanly.
    pub fn restore_if_needed() {
        let Ok(marker) = marker_path() else {
            return;
        };
        if !marker.exists() {
            return;
        }
        let adapters = read_marker(&marker);

        // Only the IP versions that were on; both at once when both were,
        // as each change restarts the adapter.
        let result = powershell(
            "$ErrorActionPreference = 'Stop'
             foreach ($a in ($env:IRMINSUL_RSC_ADAPTERS | ConvertFrom-Json)) {
                 if ($a.IPv4Enabled -and $a.IPv6Enabled) {
                     Enable-NetAdapterRsc -Name $a.Name -Confirm:$false
                 } elseif ($a.IPv4Enabled) {
                     Enable-NetAdapterRsc -Name $a.Name -IPv4 -Confirm:$false
                 } elseif ($a.IPv6Enabled) {
                     Enable-NetAdapterRsc -Name $a.Name -IPv6 -Confirm:$false
                 }
             }",
            Some(&adapters),
        );
        match result {
            Ok(_) => {
                tracing::info!(
                    "Turned Receive Segment Coalescing back on for {:?}",
                    adapters.iter().map(|a| &a.name).collect::<Vec<_>>()
                );
                let _ = fs::remove_file(&marker);
            }
            // Keep the marker to try again on the next start.
            Err(e) => tracing::warn!("Unable to turn Receive Segment Coalescing back on: {e:#}"),
        }
    }

    fn marker_path() -> Result<PathBuf> {
        let mut path = eframe::storage_dir(APP_ID).context("Storage dir not found")?;
        fs::create_dir_all(&path)?;
        path.push("rsc_restore.json");
        Ok(path)
    }

    fn read_marker(marker: &PathBuf) -> Vec<Adapter> {
        let Ok(text) = fs::read_to_string(marker) else {
            return Vec::new();
        };
        serde_json::from_str(&text).unwrap_or_else(|e| {
            tracing::warn!("Unreadable {}: {e}", marker.display());
            Vec::new()
        })
    }

    /// Run a Windows PowerShell script without flashing a console window,
    /// with `adapters` passed in [`ADAPTERS_ENV`].
    fn powershell(script: &str, adapters: Option<&[Adapter]>) -> Result<String> {
        let system_root = std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into());
        let exe =
            PathBuf::from(system_root).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
        // UTF-8 output, so adapter names in other languages survive.
        let script = format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8\n{script}");

        let mut command = Command::new(&exe);
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
            ])
            .args(["-Command", &script])
            .creation_flags(CREATE_NO_WINDOW);
        if let Some(adapters) = adapters {
            command.env(ADAPTERS_ENV, serde_json::to_string(adapters)?);
        }
        let output = command
            .output()
            .with_context(|| format!("Unable to run {}", exe.display()))?;

        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("PowerShell failed ({}): {}", output.status, stderr.trim());
        }
        Ok(stdout)
    }
}

#[cfg(not(windows))]
pub fn active_adapters() -> anyhow::Result<Vec<Adapter>> {
    Ok(Vec::new())
}

#[cfg(not(windows))]
pub fn disable() -> anyhow::Result<Vec<Adapter>> {
    anyhow::bail!("Receive Segment Coalescing can only be changed on Windows")
}

#[cfg(not(windows))]
pub fn restore_if_needed() {}

#[cfg(test)]
mod tests {
    use tracing_subscriber::prelude::*;

    use super::*;

    #[test]
    fn counts_only_oversized_drops() {
        let subscriber = tracing_subscriber::registry().with(DropDetector);
        tracing::subscriber::with_default(subscriber, || {
            let before = oversized_drops();
            tracing::warn!(
                "Packet monitor stream warning reason: {}, packet length: {}",
                122,
                9064
            );
            tracing::warn!(
                "Packet monitor stream warning reason: {}, packet length: {}",
                5,
                100
            );
            tracing::warn!("missed reading packets!!: {}", 60);
            tracing::info!("Packet monitor stream warning reason: 122, packet length: 9064");
            assert_eq!(oversized_drops() - before, 1);
        });
    }

    #[test]
    fn reads_powershell_adapter_list() {
        let json = r#"[{"Name":"이더넷","IPv4Enabled":true,"IPv6Enabled":false}]"#;
        let adapters: Vec<Adapter> = serde_json::from_str(json).unwrap();
        assert_eq!(
            adapters,
            [Adapter {
                name: "이더넷".into(),
                ipv4: true,
                ipv6: false
            }]
        );
        assert_eq!(serde_json::to_string(&adapters).unwrap(), json);
    }

    /// Runs the real query, which changes nothing.  `cargo test -- --ignored`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn queries_adapters() {
        println!("{:?}", active_adapters().unwrap());
    }
}
