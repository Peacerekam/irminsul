//! Looking at the machine's network setup: running PowerShell's network
//! cmdlets, and spotting VPNs and "game boosters" that can keep game traffic
//! from being captured or decrypted.

/// Words in an adapter's name or description that mark a VPN, mesh network
/// or game booster.  Matched case-insensitively.
const VPN_MARKERS: &[&str] = &[
    "vpn",
    "tailscale",
    "exitlag",
    "wireguard",
    "wintun",
    "tap-windows",
    "nordlynx",
    "mullvad",
    "windscribe",
    "zerotier",
    "hamachi",
    "radmin",
    "cloudflare warp",
    "gearup",
    "lagofast",
    "noping",
];

/// A network adapter that is up.  Field names match `Get-NetAdapter`.
#[derive(Debug, serde::Deserialize)]
struct UpAdapter {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "InterfaceDescription", default)]
    description: Option<String>,
}

/// Names of the adapters, among those that are up, that look like a VPN or
/// game booster.
fn find_vpns(adapters: &[UpAdapter]) -> Vec<String> {
    adapters
        .iter()
        .filter(|adapter| {
            let text = format!(
                "{} {}",
                adapter.name,
                adapter.description.as_deref().unwrap_or_default()
            )
            .to_lowercase();
            VPN_MARKERS.iter().any(|marker| text.contains(marker))
        })
        .map(|adapter| adapter.name.clone())
        .collect()
}

/// Connected VPN and game booster adapters, by name.
#[cfg(windows)]
pub fn vpn_adapters() -> anyhow::Result<Vec<String>> {
    use anyhow::Context;

    let output = powershell(
        "$up = @(Get-NetAdapter | Where-Object Status -eq 'Up' |
             Select-Object Name, InterfaceDescription)
         ConvertTo-Json -InputObject $up -Compress",
        &[],
    )?;
    let adapters: Vec<UpAdapter> = serde_json::from_str(&output)
        .with_context(|| format!("Unexpected adapter list from PowerShell: {output}"))?;
    Ok(find_vpns(&adapters))
}

#[cfg(not(windows))]
pub fn vpn_adapters() -> anyhow::Result<Vec<String>> {
    Ok(Vec::new())
}

/// Run a Windows PowerShell script without flashing a console window, with
/// extra environment variables (a safe way to pass it names, which then need
/// no quoting).  Returns its output.
#[cfg(windows)]
pub fn powershell(script: &str, env: &[(&str, &str)]) -> anyhow::Result<String> {
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;

    use anyhow::{Context, bail};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let system_root = std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into());
    let exe = PathBuf::from(system_root).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    // UTF-8 output, so adapter names in other languages survive.
    let script = format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8\n{script}");

    let output = Command::new(&exe)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
        ])
        .args(["-Command", &script])
        .envs(env.iter().copied())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .with_context(|| format!("Unable to run {}", exe.display()))?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("PowerShell failed ({}): {}", output.status, stderr.trim());
    }
    Ok(stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spots_vpns_and_boosters() {
        let json = r#"[
            {"Name":"Ethernet","InterfaceDescription":"Realtek PCIe 2.5GbE Family Controller"},
            {"Name":"Wi-Fi","InterfaceDescription":"Intel(R) Wi-Fi 6E AX211 160MHz"},
            {"Name":"vEthernet (WSL (Hyper-V firewall))","InterfaceDescription":"Hyper-V Virtual Ethernet Adapter"},
            {"Name":"Tailscale","InterfaceDescription":"Tailscale Tunnel"},
            {"Name":"이더넷 2","InterfaceDescription":"ExitLag Network Adapter"},
            {"Name":"Local Area Connection","InterfaceDescription":"TAP-Windows Adapter V9"},
            {"Name":"NoDescription","InterfaceDescription":null}
        ]"#;
        let adapters: Vec<UpAdapter> = serde_json::from_str(json).unwrap();
        assert_eq!(
            find_vpns(&adapters),
            ["Tailscale", "이더넷 2", "Local Area Connection"]
        );
    }

    /// Runs the real query, which changes nothing.  `cargo test -- --ignored`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn queries_vpn_adapters() {
        println!("{:?}", vpn_adapters().unwrap());
    }
}
