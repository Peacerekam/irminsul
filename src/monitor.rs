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
use crate::stygian::matches_stygian_packet;
use crate::{APP_ID, AppState, DataUpdated, Message, State};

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

    pub fn update_capturing_state(&mut self, capturing: bool, error: Option<String>) {
        self.app_state.capturing = capturing;
        self.app_state.capture_error = error;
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
    packets_at_last_report: u64,
    commands_at_last_report: u64,
    /// The last hint logged, so a hint is logged again only when the
    /// diagnosis changes.
    last_hint: Option<String>,
}

impl CaptureStats {
    fn start() -> Self {
        Self {
            started: Some(Instant::now()),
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
             {} game messages decoded (+{}), {} recognised",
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
        );
        self.packets_at_last_report = self.packets;
        self.commands_at_last_report = self.commands;

        // Log a hint whenever the diagnosis changes, not just the first one:
        // "no traffic yet" stops being true once the game starts.
        if started.elapsed() >= HINT_DELAY {
            let hint = self.hint();
            if let Some(text) = &hint
                && hint != self.last_hint
            {
                tracing::warn!("{text}");
            }
            self.last_hint = hint;
        }
    }

    /// A guess at why capture looks stuck, or `None` while it looks fine.
    fn hint(&self) -> Option<String> {
        if self.packets == 0 {
            Some(format!(
                "No game traffic captured yet (UDP ports {}-{}).  If Genshin is running and \
                 you are in game, the traffic is not reaching the capture.  A VPN or a \
                 \"game booster\" that reroutes traffic can cause this.",
                PORT_RANGE.0, PORT_RANGE.1
            ))
        } else if self.packets == self.unparsed {
            Some(
                "Packets are captured but none could be read as game traffic.  Please \
                 send this log to the developer."
                    .to_string(),
            )
        } else if self.commands == 0 && self.handshakes == 0 {
            Some(
                "Game traffic is captured, but the game's login was not.  Capture must be \
                 running BEFORE the game connects: close Genshin completely, keep capture \
                 running, then start the game again."
                    .to_string(),
            )
        } else if self.commands == 0 {
            Some(
                "The game's login was seen but no game messages could be decrypted.  Look \
                 above for \"didn't find decryption key\" (this build's keys do not match \
                 the game version) or \"Session key dead, relaunch game\"."
                    .to_string(),
            )
        } else if self.recognized == 0 && self.commands > 1000 {
            Some(
                "Game messages are decrypted but none were recognised as items, characters \
                 or achievements.  The game version may have changed its message format."
                    .to_string(),
            )
        } else {
            None
        }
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
                Some(msg) = self.ui_message_rx.recv() => self.handle_ui_msg(msg),
                _ = stats_timer.tick() => {
                    if self.capture_cancel_token.is_some() {
                        self.stats.report();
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

    fn handle_ui_msg(&mut self, msg: Message) {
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
            } else if let Some(history) = matches_stygian_packet(&command) {
                tracing::info!(
                    "Found Stygian Onslaught packet with {} solo and {} co-op records",
                    history.solo.len(),
                    history.coop.len()
                );
                self.player_data.process_stygian(history);
                updated.stygian_updated = Some(Instant::now());
                has_new_data = true;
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
