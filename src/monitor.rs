use std::collections::HashMap;
use std::fs;
use std::io::{BufWriter, Write};
use std::time::{Duration, Instant};

use anime_game_data::AnimeGameData;
use anyhow::{Context, Result};
use auto_artifactarium::{
    ConnectionPacket, GameCommand, GamePacket, GameSniffer, matches_achievement_packet,
    matches_avatar_packet, matches_item_packet,
};
use base64::prelude::*;
use chrono::prelude::*;
use flate2::read::GzDecoder;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::capture::{BackendType, CaptureError, PORT_RANGE, create_capture};
use crate::player_data::PlayerData;
use crate::stygian::{StygianPacket, matches_stygian_packet};
use crate::{APP_ID, AppState, DataUpdated, Message, RscNotice, State, network, rsc, wish};

struct AppStateManager {
    app_state: AppState,
    state_tx: watch::Sender<AppState>,
}

impl AppStateManager {
    fn new(app_state: AppState, state_tx: watch::Sender<AppState>) -> Self {
        Self {
            app_state,
            state_tx,
        }
    }

    pub fn update_app_state(&mut self, state: State) {
        self.app_state.state = state;
        let _ = self.state_tx.send(self.app_state.clone());
    }

    /// Also clears the capture hint, which is about the capture that ended.
    pub fn update_capturing_state(&mut self, capturing: bool, error: Option<String>) {
        self.app_state.capturing = capturing;
        self.app_state.capture_error = error;
        self.app_state.capture_hint = None;
        let _ = self.state_tx.send(self.app_state.clone());
    }

    pub fn update_capture_hint(&mut self, hint: Option<CaptureHint>) {
        self.app_state.capture_hint = hint;
        let _ = self.state_tx.send(self.app_state.clone());
    }

    pub fn update_rsc(&mut self, notice: RscNotice) {
        self.app_state.rsc = notice;
        let _ = self.state_tx.send(self.app_state.clone());
    }

    pub fn update_timestamps(&mut self, updated: DataUpdated) {
        self.app_state.updated = updated;
        let _ = self.state_tx.send(self.app_state.clone());
    }
}

/// What the capture task reports to the monitor.
enum CaptureEvent {
    Packet(Vec<u8>),
    /// The capture stopped on its own; the reason is shown in the UI.
    Failed(String),
}

/// How often capture statistics are logged while capturing.
const STATS_INTERVAL: Duration = Duration::from_secs(10);

/// How long capture may look stuck before a hint about the cause is logged.
const HINT_DELAY: Duration = Duration::from_secs(30);

/// How long after turning Receive Segment Coalescing off that packets already
/// merged may still be dropped, before further drops count as still lost.
const RSC_GRACE: Duration = Duration::from_secs(10);

/// Counts for each stage packets go through, so the log shows where they
/// stop: never captured, captured but never decrypted, or decrypted but not
/// recognised.
#[derive(Default)]
struct CaptureStats {
    started: Option<Instant>,
    last_packet: Option<Instant>,
    packets: u64,
    bytes: u64,
    /// Packets the sniffer could not make sense of (not UDP on the game
    /// ports).
    unparsed: u64,
    handshakes: u64,
    disconnects: u64,
    commands: u64,
    recognized: u64,
    /// Oversized packet drops counted before this capture started.  See
    /// [`rsc`].
    drops_at_start: u64,
    packets_at_last_report: u64,
    commands_at_last_report: u64,
}

impl CaptureStats {
    fn start() -> Self {
        Self {
            started: Some(Instant::now()),
            drops_at_start: rsc::oversized_drops(),
            ..Default::default()
        }
    }

    fn report(&mut self) {
        let Some(started) = self.started else {
            return;
        };
        let last_packet = match self.last_packet {
            Some(at) => format!("{}s ago", at.elapsed().as_secs()),
            None => "never".to_string(),
        };
        tracing::info!(
            "Capture status after {}s: {} packets (+{}, {} unreadable), {} KiB, \
             last packet {}; {} logins seen, {} disconnects; \
             {} game messages decoded (+{}), {} recognised; \
             {} packets lost for being too large",
            started.elapsed().as_secs(),
            self.packets,
            self.packets - self.packets_at_last_report,
            self.unparsed,
            self.bytes / 1024,
            last_packet,
            self.handshakes,
            self.disconnects,
            self.commands,
            self.commands - self.commands_at_last_report,
            self.recognized,
            rsc::oversized_drops() - self.drops_at_start,
        );
        self.packets_at_last_report = self.packets;
        self.commands_at_last_report = self.commands;
    }

    /// A guess at why capture looks stuck, or `None` while it looks fine.
    /// VPN names are filled in later, by [`Monitor::update_hint`].
    fn hint(&self) -> Option<CaptureHint> {
        if self.packets == 0 {
            Some(CaptureHint::NoTraffic { vpns: Vec::new() })
        } else if self.packets == self.unparsed {
            Some(CaptureHint::Unreadable)
        } else if self.commands == 0 && self.handshakes == 0 {
            Some(CaptureHint::LoginMissed)
        } else if self.commands == 0 {
            Some(CaptureHint::NotDecrypted { vpns: Vec::new() })
        } else if self.recognized == 0 && self.commands > 1000 {
            Some(CaptureHint::NotRecognised)
        } else {
            None
        }
    }
}

/// Why capture looks stuck, logged and shown under Packet Capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureHint {
    /// Nothing captured on the game's ports.
    NoTraffic { vpns: Vec<String> },
    /// Packets captured, but none readable as game traffic.
    Unreadable,
    /// Game traffic captured, but not the login, which carries the key.
    LoginMissed,
    /// The login was seen, but nothing could be decrypted.
    NotDecrypted { vpns: Vec<String> },
    /// Messages decrypted, but none recognised.
    NotRecognised,
}

impl CaptureHint {
    /// The connected VPNs and game boosters, for the hints they may explain.
    fn vpns_mut(&mut self) -> Option<&mut Vec<String>> {
        match self {
            Self::NoTraffic { vpns } | Self::NotDecrypted { vpns } => Some(vpns),
            _ => None,
        }
    }

    fn log_text(&self) -> String {
        let vpns = |vpns: &[String]| {
            if vpns.is_empty() {
                String::new()
            } else {
                format!("  Connected VPNs or game boosters: {}.", vpns.join(", "))
            }
        };
        match self {
            Self::NoTraffic { vpns: names } => format!(
                "No game traffic captured yet (UDP ports {}-{}).  If Genshin is running and \
                 you are in game, the traffic is not reaching the capture.  A VPN or a \
                 \"game booster\" that reroutes traffic can cause this.{}",
                PORT_RANGE.0,
                PORT_RANGE.1,
                vpns(names)
            ),
            Self::Unreadable => "Packets are captured but none could be read as game \
                traffic.  Please send this log to the developer."
                .to_string(),
            Self::LoginMissed => "Game traffic is captured, but the game's login was not.  \
                Capture must be running BEFORE the game connects: close Genshin completely, \
                keep capture running, then start the game again."
                .to_string(),
            Self::NotDecrypted { vpns: names } => format!(
                "The game's login was seen but no game messages could be decrypted.  Look \
                 above for \"didn't find decryption key\" (this build's keys do not match \
                 the game version) or \"Session key dead, relaunch game\".  A VPN or game \
                 booster can also cause this.{}",
                vpns(names)
            ),
            Self::NotRecognised => "Game messages are decrypted but none were recognised as \
                items, characters or achievements.  The game version may have changed its \
                message format."
                .to_string(),
        }
    }

    /// The hint as shown under Packet Capture.
    pub fn ui_text(&self) -> String {
        let culprit = |vpns: &[String]| {
            if vpns.is_empty() {
                "a VPN or game booster (Tailscale, ExitLag...)".to_string()
            } else {
                vpns.join(", ")
            }
        };
        match self {
            Self::NoTraffic { vpns } => format!(
                "No game traffic captured yet. If you're already in game, {} may be \
                 rerouting it: turn it off, then restart the game.",
                culprit(vpns)
            ),
            Self::Unreadable => "Traffic is captured but can't be read as game traffic. \
                Please send a bug report (bug icon)."
                .to_string(),
            Self::LoginMissed => "The game was already logged in when capture started. \
                Close the game completely, then start it again while Irminsul is capturing."
                .to_string(),
            Self::NotDecrypted { vpns } => format!(
                "The game's login was seen, but its messages can't be decrypted. {} may be \
                 interfering: turn it off, then restart the game. Otherwise this version of \
                 Irminsul may not support the current game version.",
                capitalize(&culprit(vpns))
            ),
            Self::NotRecognised => "Game messages are decrypted, but none were recognised. \
                This version of Irminsul may not support the current game version."
                .to_string(),
        }
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub struct Monitor {
    app_state: AppStateManager,
    ui_message_rx: mpsc::UnboundedReceiver<Message>,
    log_packet_rx: watch::Receiver<bool>,
    player_data: PlayerData,
    sniffer: GameSniffer,
    capture_cancel_token: Option<CancellationToken>,
    capture_tx: mpsc::UnboundedSender<CaptureEvent>,
    capture_rx: mpsc::UnboundedReceiver<CaptureEvent>,
    capture_backend: BackendType,
    stats: CaptureStats,
    /// When Receive Segment Coalescing was turned off, and the oversized
    /// packet drops counted by the end of [`RSC_GRACE`].
    rsc_disabled: Option<(Instant, u64)>,
}

impl Monitor {
    pub async fn new(
        state_tx: watch::Sender<AppState>,
        mut ui_message_rx: mpsc::UnboundedReceiver<Message>,
        log_packet_rx: watch::Receiver<bool>,
        capture_backend: BackendType,
    ) -> Result<Self> {
        let mut app_state = AppStateManager::new(state_tx.borrow().clone(), state_tx.clone());
        let game_data = get_database(&mut app_state, &mut ui_message_rx).await?;
        let player_data = PlayerData::new(game_data);
        let keys = load_keys()?;
        let sniffer = GameSniffer::new().set_initial_keys(keys);
        let (capture_tx, capture_rx) = mpsc::unbounded_channel();

        Ok(Self {
            app_state,
            player_data,
            ui_message_rx,
            log_packet_rx,
            sniffer,
            capture_cancel_token: None,
            capture_tx,
            capture_rx,
            capture_backend,
            stats: CaptureStats::default(),
            rsc_disabled: None,
        })
    }

    pub async fn run(mut self) {
        self.app_state.update_app_state(State::Main);
        tracing::info!("Ready");

        let mut stats_timer = tokio::time::interval_at(
            tokio::time::Instant::now() + STATS_INTERVAL,
            STATS_INTERVAL,
        );
        stats_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            #[rustfmt::skip]
            tokio::select! {
                Some(event) = self.capture_rx.recv() => self.handle_capture_event(event),
                Some(msg) = self.ui_message_rx.recv() => self.handle_ui_msg(msg).await,
                _ = stats_timer.tick() => {
                    if self.capture_cancel_token.is_some() {
                        self.stats.report();
                        self.update_hint().await;
                        self.check_rsc().await;
                    }
                }
            }
        }
    }

    fn handle_capture_event(&mut self, event: CaptureEvent) {
        match event {
            CaptureEvent::Packet(packet) => self.handle_packet(packet),
            CaptureEvent::Failed(error) => {
                tracing::error!("Capture stopped: {error}");
                self.stats.report();
                self.capture_cancel_token = None;
                self.app_state.update_capturing_state(false, Some(error));
            }
        }
    }

    /// Log and show a hint whenever the diagnosis changes, not just the
    /// first one: "no traffic yet" stops being true once the game starts.
    async fn update_hint(&mut self) {
        let Some(started) = self.stats.started else {
            return;
        };
        if started.elapsed() < HINT_DELAY {
            return;
        }

        let mut hint = self.stats.hint();
        let kind = |hint: &Option<CaptureHint>| hint.as_ref().map(std::mem::discriminant);
        if kind(&hint) == kind(&self.app_state.app_state.capture_hint) {
            return;
        }

        if let Some(vpns) = hint.as_mut().and_then(CaptureHint::vpns_mut) {
            match tokio::task::spawn_blocking(network::vpn_adapters).await {
                Ok(Ok(found)) => *vpns = found,
                Ok(Err(e)) => tracing::warn!("Unable to look for VPN adapters: {e:#}"),
                Err(e) => tracing::warn!("Looking for VPN adapters failed: {e}"),
            }
        }
        if let Some(hint) = &hint {
            tracing::warn!("{}", hint.log_text());
        }
        self.app_state.update_capture_hint(hint);
    }

    /// Offer to turn off Receive Segment Coalescing once pktmon drops
    /// packets for being too large, or say so if they are still dropped with
    /// it off.
    async fn check_rsc(&mut self) {
        let drops = rsc::oversized_drops();
        match self.app_state.app_state.rsc {
            RscNotice::None if drops > 0 => {
                tracing::warn!(
                    "{drops} packets were too large for pktmon to capture and were lost.  \
                     The network adapter's Receive Segment Coalescing merges game packets \
                     into large ones."
                );
                let notice = match tokio::task::spawn_blocking(rsc::active_adapters).await {
                    Ok(Ok(adapters)) if adapters.is_empty() => {
                        tracing::warn!(
                            "No physical network adapter has Receive Segment Coalescing on, \
                             so something else is merging packets"
                        );
                        RscNotice::NotFound
                    }
                    Ok(Ok(adapters)) => {
                        tracing::info!("Receive Segment Coalescing is on for {adapters:?}");
                        RscNotice::Offer(adapters.into_iter().map(|a| a.name).collect())
                    }
                    Ok(Err(e)) => {
                        tracing::error!("Unable to list network adapters: {e:#}");
                        RscNotice::Failed(format!("Couldn't list network adapters: {e:#}"))
                    }
                    Err(e) => {
                        tracing::error!("Listing network adapters failed: {e}");
                        RscNotice::Failed(format!("Couldn't list network adapters: {e}"))
                    }
                };
                self.app_state.update_rsc(notice);
            }
            RscNotice::Disabled(_) => {
                let Some((at, baseline)) = &mut self.rsc_disabled else {
                    return;
                };
                if at.elapsed() < RSC_GRACE {
                    *baseline = drops;
                } else if drops > *baseline {
                    tracing::warn!(
                        "{} more packets lost for being too large with Receive Segment \
                         Coalescing off",
                        drops - *baseline
                    );
                    self.app_state.update_rsc(RscNotice::StillLost);
                }
            }
            _ => (),
        }
    }

    async fn disable_rsc(&mut self) {
        self.app_state.update_rsc(RscNotice::Disabling);
        let notice = match tokio::task::spawn_blocking(rsc::disable).await {
            Ok(Ok(adapters)) => {
                self.rsc_disabled = Some((Instant::now(), rsc::oversized_drops()));
                RscNotice::Disabled(adapters.into_iter().map(|a| a.name).collect())
            }
            Ok(Err(e)) => {
                tracing::error!("Unable to turn off Receive Segment Coalescing: {e:#}");
                RscNotice::Failed(format!("Couldn't turn off RSC: {e:#}"))
            }
            Err(e) => {
                tracing::error!("Turning off Receive Segment Coalescing failed: {e}");
                RscNotice::Failed(format!("Couldn't turn off RSC: {e}"))
            }
        };
        self.app_state.update_rsc(notice);
    }

    async fn handle_ui_msg(&mut self, msg: Message) {
        match msg {
            Message::StartCapture => {
                if self.capture_cancel_token.is_some() {
                    tracing::warn!("Capture start request with an existing cancel token");
                }

                // Spawn capture task.
                tracing::info!("Starting capture using {:?}", self.capture_backend);
                let cancel_token = CancellationToken::new();
                tokio::spawn(capture_task(
                    cancel_token.clone(),
                    self.capture_tx.clone(),
                    self.capture_backend,
                ));
                self.capture_cancel_token = Some(cancel_token);
                self.stats = CaptureStats::start();
                self.app_state.update_capturing_state(true, None);
            }
            Message::StopCapture => {
                let Some(cancel_token) = self.capture_cancel_token.take() else {
                    tracing::warn!("Capture stop request with no current cancel token");
                    return;
                };
                cancel_token.cancel();
                tracing::info!("Capture stopped by user");
                self.stats.report();
                self.app_state.update_capturing_state(false, None);
            }
            Message::ExportGenshinOptimizer(settings, reply_tx) => {
                let _ = reply_tx.send(self.player_data.export_genshin_optimizer(&settings));
            }
            Message::ExportStygian(reply_tx) => {
                let _ = reply_tx.send(self.player_data.export_stygian());
            }
            Message::GetWishUrl(reply_tx) => {
                // In its own task, so a slow reply doesn't hold up packets.
                tokio::spawn(async move {
                    let _ = reply_tx.send(wish::find_working_url().await);
                });
            }
            Message::DisableRsc => self.disable_rsc().await,
            _ => (),
        }
    }

    fn handle_packet(&mut self, packet: Vec<u8>) {
        let stats = &mut self.stats;
        if stats.packets == 0 {
            tracing::info!("First packet captured ({} bytes)", packet.len());
        }
        stats.packets += 1;
        stats.bytes += packet.len() as u64;
        stats.last_packet = Some(Instant::now());

        let commands = match self.sniffer.receive_packet(packet) {
            Some(GamePacket::Commands(commands)) => commands,
            Some(GamePacket::Connection(ConnectionPacket::HandshakeRequested)) => {
                stats.handshakes += 1;
                tracing::info!("Game login handshake seen");
                return;
            }
            Some(GamePacket::Connection(ConnectionPacket::Disconnected)) => {
                stats.disconnects += 1;
                tracing::info!("Game disconnected");
                return;
            }
            Some(GamePacket::Connection(_)) => return,
            None => {
                stats.unparsed += 1;
                return;
            }
        };

        if stats.commands == 0 && !commands.is_empty() {
            tracing::info!("First game message decrypted");
        }
        stats.commands += commands.len() as u64;

        let log_packets = *self.log_packet_rx.borrow_and_update();

        let mut updated = self.app_state.app_state.updated.clone();
        let mut has_new_data = false;

        for command in commands {
            let _span = tracing::info_span!("packet id {}", command.command_id);
            if log_packets {
                if let Err(e) = log_command(&command) {
                    tracing::info!("error logging command {e}");
                }
            }

            if let Some(items) = matches_item_packet(&command) {
                tracing::info!("Found item packet with {} items", items.len());
                self.player_data.process_items(&items);
                updated.items_updated = Some(Instant::now());
                has_new_data = true;
            } else if let Some(avatars) = matches_avatar_packet(&command) {
                tracing::info!("Found avatar packet with {} avatars", avatars.len());
                self.player_data.process_characters(&avatars);
                updated.characters_updated = Some(Instant::now());
                has_new_data = true;
            } else if let Some(achievements) = matches_achievement_packet(&command) {
                tracing::info!(
                    "Found achievement packet with {} achievements",
                    achievements.len()
                );
                self.player_data.process_achievements(&achievements);
                updated.achievements_updated = Some(Instant::now());
                has_new_data = true;
            } else if let Some(packet) = matches_stygian_packet(&command) {
                match packet {
                    StygianPacket::Own(history) => {
                        tracing::info!(
                            "Found Stygian Onslaught packet with {} solo and {} co-op records",
                            history.solo.len(),
                            history.coop.len()
                        );
                        self.player_data.process_stygian(history);
                        updated.stygian_updated = Some(Instant::now());
                        has_new_data = true;
                    }
                    StygianPacket::Other { uid } => {
                        tracing::info!(
                            "Ignored another player's Stygian Onslaught records (UID {uid})"
                        );
                    }
                }
            }
        }

        if has_new_data {
            self.stats.recognized += 1;
            self.app_state.update_timestamps(updated);
        }
    }
}

async fn get_database(
    app_state: &mut AppStateManager,
    _ui_message_rx: &mut mpsc::UnboundedReceiver<Message>,
) -> Result<AnimeGameData> {
    app_state.update_app_state(State::CheckingForData);

    static DATABASE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/game_data.gz"));
    let reader = GzDecoder::new(DATABASE);
    let db = anime_game_data::AnimeGameData::new_from_reader(reader)?;

    Ok(db)
}

/// Reads packets until cancelled.  Failures are sent to the monitor rather
/// than returned: nothing awaits this task, so a returned error would be lost.
async fn capture_task(
    cancel_token: CancellationToken,
    capture_tx: mpsc::UnboundedSender<CaptureEvent>,
    backend: BackendType,
) {
    let mut capture = match create_capture(backend) {
        Ok(capture) => capture,
        Err(e) => {
            let _ = capture_tx.send(CaptureEvent::Failed(format!(
                "Unable to start packet capture using {backend:?}: {e:#}"
            )));
            return;
        }
    };
    tracing::info!("starting capture");
    loop {
        let packet = tokio::select!(
            packet = capture.next_packet() => packet,
            _ = cancel_token.cancelled() => break,
        );
        let packet = match packet {
            Ok(packet) => packet,
            // The capture is gone; retrying would spin forever.
            Err(e @ (CaptureError::CaptureClosed | CaptureError::ChannelClosed)) => {
                let _ = capture_tx.send(CaptureEvent::Failed(format!("Packet capture ended: {e}")));
                return;
            }
            Err(e) => {
                tracing::error!("Error receiving packet: {e}");
                continue;
            }
        };

        if capture_tx.send(CaptureEvent::Packet(packet)).is_err() {
            tracing::error!("Monitor is gone, stopping capture");
            return;
        }
    }
    tracing::info!("ending capture");
}

fn log_command(command: &GameCommand) -> Result<()> {
    let mut packet_log_path = eframe::storage_dir(APP_ID).context("Storage dir not found")?;
    packet_log_path.push("packet_log");
    fs::create_dir_all(&packet_log_path)?;

    let now = Local::now();
    packet_log_path.push(format!(
        "{}-{}.bin",
        now.format("%Y-%m-%d_%H-%M-%S%.f"),
        command.command_id
    ));

    let file = fs::File::create(&packet_log_path)
        .with_context(|| format!("can't create file {packet_log_path:?}"))?;
    let mut writer = BufWriter::new(file);
    writer.write_all(&command.proto_data)?;

    Ok(())
}

fn load_keys() -> Result<HashMap<u16, Vec<u8>>> {
    let keys: HashMap<u16, String> = serde_json::from_slice(include_bytes!("../keys/gi.json"))?;

    keys.iter()
        .map(|(key, value)| -> Result<_, _> { Ok((*key, BASE64_STANDARD.decode(value)?)) })
        .collect::<Result<HashMap<_, _>>>()
}
